Added
- `mimic build --size`: a release build optimised for size (every function of the program and the runtime compiled for size, no padding between functions, the symbol table stripped, output in `target/size/`), which then shows the executable's size by section: code, read-only data, data, unwinding tables, the rest, and the memory zeroed at start (with `--emit-json`, as `"size"` in the artifact). Hello world: 8 KB of code on macOS, 13 KB on Windows, 39 KB static on Linux (musl). See [docs/cli.md](docs/cli.md#profiles).

Changed
- Release executables keep only what they use: the constants a call passes to the runtime's generic entries (`print`, a primitive picked by number) are carried into them after the cold code is optimised, and what no call reaches is left out. `print(fib(38))` no longer brings every array kernel: `fib` 166 → 72 KB on macOS (code 104 → 22 KB), hello world 89 → 71 KB (code 24 → 10 KB). On Linux the corpus's median executable is 166.8 → 144.5 KB, hello world 55 → 37 KB. `MIMIC_LATE_SCCP=0` turns it off.
- Printing a text writes it as it is, without the formatter, so a program printing only texts carries no number formatting.
- The sampling profiler is only in the executables `mimic profile` builds, no longer in every one.
- On Windows the runtime's clock is the system's own, no longer MinGW's `clock_gettime`, which brought all of winpthreads into every executable: hello world's code 64 → 15 KB.

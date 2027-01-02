# Brief: the corpus's median executable a third smaller than in 0.4.3 (0.4.10)

**Goal.** The median release executable of the benchmark corpus on Linux
(`tools/sizes.py`, CI's `rc-count` workflow, the system C library) a third
under 0.4.3's 129.6 KB: about 86 KB. It was 144.5 KB after #654. No program
slower: the speed gate stays clean.

**Where the bytes are (study, 2027-01-02).** The median program is
`bsearch` (144.5 KB file, 86.8 KB `.text`). Its sections on Linux:
`.text` 86.8 KB, `.rela.dyn` 12.4 KB, `.data.rel.ro` 8.2 KB, `.rodata`
6.1 KB, `.eh_frame` 3.6 KB, the rest under 2 KB each, and the padding GNU
ld puts between the segments in the file (`-z separate-code`, its default
on x86-64). On macOS the same program's code is 75 KB in 67 functions.
The largest: `reduce_range` 15 KB, `mim_std_sort` 12 KB, `mim_array_lit`
5 KB, `fmt_val` 5 KB. Function alignment is about 2 KB of that.

- `reduce_range` is one kernel for the four reductions (`+/ ×/ ⌈/ ⌊/`),
  each over every element type. It runs through `parallel_for`'s function
  pointer, so the constant operation a program passes (`mim_reduce_i64(P_SUM,
  …)`) never reaches it, and the whole thing stays.
- `.rela.dyn` is the position-independent executable's relative
  relocations (the runtime's tables of pointers). glibc 2.36 and later
  read them packed (DT_RELR), a few hundred bytes instead.

**Plan.**

1. Reductions: one kernel per operation, picked by the operation where it
   is called, so the constant is folded there and only the kernel used is
   kept.
2. Linux, linked by the system's compiler driver: `-z noseparate-code` (no
   file padding between segments; they stay mapped apart in memory) and,
   when the system's glibc is 2.36 or later, `-z pack-relative-relocs`.
3. The symbol table: the suffix the split into parts gives every local
   symbol (`.mim.<16 hex digits>`) shortened to `.mim`.
4. Measure the corpus on CI (`rc-count`, `tools/sizes.py`, which now also
   lists the largest symbols) and the speed gate.

**Results (CI, Linux x86-64, 139 programs).**

| | median file |
|---|---|
| dev (#654) | 144.5 KB |
| 1 + 2 | 136.9 KB, but the code grew in 79 programs |
| 2 alone | 131.2 KB, every program smaller (8 to 28.6 KB), hello world 57.2 → 45.0 KB |
| 2 + 3 | 130.5 KB |

Step 1 was measured and taken back. `bsearch` lost 7 KB of code, but a
program that reaches `mim_prim1` (the primitive picked at run time) carries
all four kernels, and each repeats the whole switch on the element type.
`backprop` +30 KB, `filters_stencil` +22 KB. Step 3 is worth about 4 KB on
macOS (`lru` 133.1 → 129.2 KB); on Linux the runners' CPUs differ between
runs (the code is made for the runner's own CPU), which hides a few KB.

**Left, with the evidence.** The target, 86 KB, is not reached: 130.5 KB.

- The symbol table and padding are about 35 KB of the median program
  (`paths`: 136.0 KB file, 100.5 KB in loaded sections). On macOS, 222 of
  `lru`'s 368 symbols are data: 142 of them string constants the split
  made global. Keeping them local to their part, or leaving data symbols
  out of the table, is the next cut. Crash reports need the function
  symbols.
- The runtime's generic kernels (`fmt_val` 5.9 KB, `mim_array_lit` 5.2 KB,
  `mim_std_sort` 12 KB, `reduce_range` 15 KB where a program reduces) are
  kept whole for any element type. Splitting them by type needs the
  compiler to promise a list's storage at the call. Narrowed lists (bytes
  stored for `[i64]`) make that unsafe without more work in the code
  generator.
- Splitting `binop_range` by operator makes programs with a dynamic
  operator larger (22 copies of the loop), as step 1 showed for
  reductions.

**Next step taken: the symbols of the parts (size-symbols).** A release
build compiled in parts (shim.cpp, `mimic_split_codegen`) made every local
variable a hidden global so any part could reach it. Now a variable only
one part uses moves into that part and stays local (`one_part_locals`;
the functions stay where `place_parts` put them), and a constant of at most
16 bytes or a C string that several parts use, naming no other global, is
copied into each part using it (`copied_constants`; the linker keeps one of
equal C strings). Function symbols are all kept: crash reports and
profiles name functions by them. `lru` on macOS: 368 → 215 symbols,
125.2 → 124.4 KB after the first half.

Measured by the probe workflow (`sizes=true`, base dev, both compilers on
the same runner, 140 programs):

| | median before | median after | programs smaller / larger |
|---|---|---|---|
| Linux x86-64 | 127.0 KB | 118.1 KB | 73 / 11 (at most +40 B) |
| Windows x86-64 | 149.0 KB | 135.7 KB | 79 / 1 (+512 B) |
| macOS arm64 | 132.5 KB | 133.2 KB | 78 / 14 (corpus −1.8%) |

Hello world is one part: unchanged. On macOS a file grows by whole 16 KB
pages: a few programs' `__TEXT` crossed a page edge (`xxhash32` +16.6 KB,
its code the same), which moves the median there. Speed unchanged (`lru`,
`bsearch`, `fib`, `json` on the three systems, within 2%).

Left, with the evidence:

- macOS segments: in `lru`, `__DATA_CONST` is a 16 KB page of the file
  for 832 bytes (the GOT and a few constants), `__DATA` another for 376
  bytes. Moving `__DATA_CONST` into `__DATA` saves a page in every
  program, but the GOT then stays writable after loading. Not taken.
- Linux: the runtime's tables of pointers, `.data.rel.ro`, 7 KB even in
  hello world.
- The function symbols (needed) and the runtime's generic kernels, as
  above.

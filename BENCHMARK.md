# Mimic benchmarks

Mimic aims to be the fastest programming language. This file defines what that claim means and how it gets measured, and it records where Mimic stands today, including where it is slow. Numbers here are only ever **measured**, never estimated.

## Rules

1. **Like for like.** Every benchmark exists in Mimic, C and Rust. Each version uses the same algorithm, written idiomatically for that language, with no hand-written assembly. Every version prints the same result, and the runner checks it.
2. **Fastest build of each language:**

   | Language | Build command |
   |---|---|
   | Mimic | `mimic build` (release is the default) |
   | C | `mimic cc -O3 -mcpu=native` (the Clang inside `mimic`) |
   | Rust | `cargo build --release` with `-C target-cpu=native` |

3. **Two scores per benchmark:**
   * **Single-core** (`MIMIC_THREADS=1`), which measures code quality.
   * **All cores**, the default, which measures what users actually get. The other languages run their straightforward version, which for C and Rust is usually sequential. Mimic's parallelism is automatic, so it counts.
   * **Rust + Rayon, all cores**: the hand-parallelised Rust version (`bench/<name>/rayon/`, the same algorithm with Rayon's parallel iterators, `join` or `par_sort_unstable`), next to Mimic on all cores. It shows what parallel code written by hand gets, against Mimic's parallelism without annotations.
4. **Statistics:** each measurement is the best of 5 wall-clock runs, after one warm-up run. On macOS the first launch of a new binary is slowed by a security scan, and the warm-up absorbs it. The held-out set times its versions in turns and keeps every round: next to the best ratio it reports each program's median ratio, taken round by round (C and Mimic timed seconds apart), with a 95% confidence interval (a percentile bootstrap over the rounds, 2,000 resamples from a fixed seed), and the geometric mean of the medians with its own interval. The best shows what the code can do once the machine is quiet; the median and its interval show how much one run can be trusted, as Georges, Buytaert and Eeckhout (2007) and Kalibera and Jones (2013) ask of performance claims. Every table ends with how it was measured (rule 9).
5. **Score:** each result is reported as a ratio to C (`time / C time`). Below 1.0 means faster than C.
6. **Noise:** `bench/run.py --noise N` runs the speed gate's own comparison (rule 8) N times with the same compiler on both sides, so every difference is noise, and records each benchmark's widest move on the machine (`bench/noise/<platform>.json`; the bench workflow's `noise` input runs it on GitHub's machines). A first measurement of the ratio to C across whole rounds, minutes apart, overstated it (a median of 26% on macOS): the gate compares runs seconds apart. Measured this way on GitHub's machines (8 rounds, each machine a third of the corpus, 2026-11-19): a median of 1.7% on Linux, 2.0% on Windows and 5.2% on macOS (virtual M1 machines), so the gate is tight on Linux and Windows; 17 of macOS's 108 measurements (54 benchmarks, one core and all) are too noisy to gate there, and 2 of Linux's and 1 of Windows's.
7. **Share of the machine:** `bench/machine/` measures the machine's limits once: the peak floating-point rate (fused multiply-adds on the widest registers) and the memory bandwidth (the STREAM triad), on one core and on all. A benchmark whose work counts against one of them declares it in `meta.json` (`{"bound": "compute", "flops": N}` or `{"bound": "memory", "bytes": N}`), and its results also show as a share of that limit, so a result that matches C but leaves most of the machine idle is visible. Benchmarks limited by latency, branches or allocation (fib, tree, http, json, …) have no such share. Above 100% means hardware beyond the CPU's vector units did the work (Apple's matrix unit, later the GPU).
8. **The speed gate:** a change's compiler is compared with the compiler it changes, both built in the same CI job and timed in turns (before, after, before, after, …) on that machine, on one core and on all; `bench/run.py --gate BEFORE` does it. A benchmark slower by more than its tolerance in 2 of 3 measurements is measured 3 times more at the end of the run, minutes later, and fails only if slower in 2 of those 3 too: the shared machines slow down for a while now and then, and measurements seconds apart all fall into such a spell, where a real slowdown is still there minutes later. On Linux, where `perf stat` counts (CI installs perf and sets `kernel.perf_event_paranoid=1`), a benchmark over the tolerance in wall time is also measured with perf (instructions, cycles, cache misses, each side's least of 2 runs) and is slower only if the instructions or the cycles are over the tolerance too; wall time alone is reported as "noise?" and does not fail (at the 0.4.8 release `coins`, `nbody` and `trie` were runner noise). Where perf has no counters the gate runs valgrind's cachegrind on each side (cache and branch simulation; deterministic, so once; on a build for `x86-64-v3`, since valgrind has no AVX-512 and a host-specific build dies at its start, which once counted only that start as the whole run; the log names each counted binary and its counts, and the gate first checks that `bsearch` without LLVM's optimizer counts at least twice the instructions of the normal build, failing the job if the counters see nothing) and compares the instructions and a cost, instructions + 10 × L1 misses + 100 × last-level misses + 15 × branch mispredicts (a CPU's rough cycle costs), flagging a benchmark if either is over the tolerance: the instructions alone missed `bsearch` twice as slow with 2% more instructions. A wall-time slowdown over 30% that repeats in the retests counts whatever the counters say. Where valgrind counts, the gate also counts every benchmark's instructions on one core on both sides (builds for `x86-64-v3`, several counted at once after the timing), and a rise of more than 0.5% fails by itself, whatever the wall time says: the counts are deterministic, so a 1% rise that wall time on a shared machine cannot see still fails (measured 2026-12-31 on the gate of #623, whose two compilers make the same code: 135 of the corpus's 136 programs other than servers counted the same to the instruction on both sides and `filters_stencil` 1,080 apart in 1.9 G, 0.00006%; `bsearch` counted twice, 689 apart in 1.1 G; the cost, whose cache simulation sees where memory lands, moved up to 1.6%, so it does not fail by itself; the counting adds 5 to 7 minutes to each Linux machine). Its self-check proves it at the start of every run: `bsearch` built with `MIMIC_DEBUG_PAD=N` (an empty loop of N turns the compiler keeps, N set for 1% more instructions from a first padded build) must count 0.8 to 1.2% more and be flagged, and the normal build counted twice must count the same. GitHub's standard Linux runners are virtual machines with no hardware counters ("The instructions event is not supported", measured 2026-12-30, with perf installed and `perf_event_paranoid=1`), so there the gate falls back, as it does where perf is missing (macOS, Windows): counters apply on AWS machines and any Linux host with a PMU. Without counters the gate keeps wall time with the retest at the end of the run, and says so in its verdict file, whose table has a Counters column. Each measurement is the best of at least 3 runs per side, and of more for a short benchmark: until each side has run for a second (at most 30 runs), since the best of 3 runs of 50 ms could still move 20%. The tolerance is twice that benchmark's measured noise on that platform, at least 5% (two builds of the same code differ by a few percent, from where the code lands in memory; at least 15% on all cores on macOS, whose shared three-core machines swung 10 to 16% from run to run on a different benchmark each time, six false alarms in one week) and at most 25%; a benchmark whose noise needs more than 25% there is measured and reported but not gated, since no tolerance would tell its slowdowns from its noise. Numbers recorded in another run are not compared: each CI job gets a different machine, and the same code measured 52% apart on two of them. The gate runs on release pull requests (against `main`, required), every night on `dev` (against `main`), and on pull requests into `dev` that change the compiler, the runtime or the benchmarks (against `dev`, reported). Each run also checks itself: the new compiler building without LLVM's optimizer (`--inject`, `MIMIC_DEBUG_DISABLE=optimizer`) must fail it. In CI each system's benchmarks are split across three machines, each comparing both compilers on its own share, so every comparison still happens on one machine; the check against a build without LLVM's optimizer runs on pull requests into `main` and every night.
9. **What a result is published with:** every results table ends with "How this was measured": the date, the machine (a GitHub-hosted shared runner, a dedicated AWS machine, or local), the CPU, cores, memory and operating system, the commit, the Mimic version, the C compiler and its flags, the method (runs, rounds, how long), and Python for the runner, as SPEC's run rules ask of a result; `--json` keeps the same under `setup`, with every round's times. The figures a release states come from `aws-heldout.yml`: a published Mimic installed as users install it, on a dedicated AWS machine (on-demand, ended when the job ends) instead of a shared runner, at least 10 rounds per program and until each version has run 5 seconds. The C baseline is the Clang inside `mimic` (rule 2); `--system-cc` also builds every C version with the system's own compiler (GCC on Linux, Apple Clang on macOS, MinGW GCC or Clang on Windows) and reports Mimic against it and the baseline against it, so a weak baseline would show. The held-out workflow passes it on every run.

## Benchmark suite

| # | Benchmark | Stresses | Mimic features |
|---|---|---|---|
| 1 | `fib(35)` | calls, scalar arithmetic | recursion → nets, native fallback |
| 2 | `nbody` (1M steps) | floating point, small records | `evolve`, records, unboxed f64 |
| 3 | `mandelbrot` (4000²) | per-pixel compute | `each`, data parallelism, SIMD |
| 4 | `matmul` (1024²) | memory bandwidth, blocking | arrays, kernels, fusion |
| 5 | `sum-of-squares` (100M) | memory wall | kernel fusion (`xs × xs ▷ gather(+)`) |
| 6 | `prefix-sum` (100M) | scan | `trail` |
| 7 | `sort` (10M ints) | branches, memory | array primitive |
| 8 | `tree` (build and fold a depth-22 tree) | allocation, sharing | `arms`, nets, reference-count elision |
| 9 | `json` (encode and decode 300,000 records, 21 MB) | strings, numbers, records | `json::encode`, `json::decode[T]` |
| 10 | `http` (hello-world server, 400,000 requests) | I/O, concurrency | `http::serve`, event loop, keep-alive |
| 11 | `ui` (10k-row list, 20 frames of view + diff) | building and comparing screens | `view`, `ui::diff`, `¨` |
| 12 | `records` (1M records updated 5 times) | records, immutability | `with`, `¨` |
| 13 | `scale` (30 1080p frames resized to 4 resolutions) | bytes, integer arithmetic, index math | `[u8]`, fused `¨`, `bytes::from` |
| 14 | `filters` (a 1080p image through 5 filters) | stencils, small sorts | fused `¨`, lists in registers, `sort` |
| 15 | `qoi` (encode and decode a 1024×768 QOI image, 5 times) | sequential state machine, byte output | `settle`, records, `push`/`concat`/`put` in place |
| 16 | `paths` (Dijkstra and A* on a 600×600 grid) | a binary heap, branches | `settle`, records, `put` in place |

**The 0.4.0 corpus:** everyday algorithms, each in Mimic, C and Rust, each checked against an independent reference (Python's `zlib`, `hashlib`, the `xxhash` and `mmh3` libraries, or a reference implementation). What is awkward or slow in Mimic goes into [docs/gaps.md](docs/gaps.md) with the 0.4 step that fixes it; once an algorithm is fast and tested, the same code goes into the standard library (ciphers excepted).

| Group | Benchmarks |
|---|---|
| Hashing and checksums | `crc32`, `adler32`, `fnv1a`, `murmur3`, `xxhash32` (8 MiB each), `sha256` (2 MiB), `xxhash64` (8 MiB), `md5` (8 MiB, against `hashlib`), `siphash` (SipHash-2-4 of 2,000,000 16-byte keys, checked against the paper's test vector), `crc64` (CRC-64/XZ, 8 MiB), `sha1` (4 MiB, against `hashlib`), `chacha20` (the RFC 8439 cipher over 8 MiB, blocks in parallel; checked against the RFC's test vector) |
| Parsing | `csv` (400,000 rows, quoted fields), `expr` (300,000 expressions, precedence climbing), `tokenize` (200,000 lines of C-like code), `url` (300,000 URLs), `http_parse` (200,000 requests in one stream), `regex` (a Thompson NFA: 4 patterns × 50,000 strings, against Python's `re`), `numparse` (2,000,000 integers from text), `semver` (1,000,000 versions parsed into one sortable number each, sorted, written back), `ini` (100,000 sections, every line on its own: its section is a `trail(+)` of the headers; against Python's `configparser`) |
| Graphs | `bfs` (a queue, 200,000 nodes, 1,000,000 edges), `components` (union-find), `topo` (Kahn's algorithm by levels), `pagerank` (20 iterations), on random graphs from splitmix64; `paths` (Dijkstra and A*) is above, `mst` (Kruskal, 200,000 nodes, 1,000,000 edges), `bellman` (Bellman-Ford rounds, 50,000 nodes), `bipartite` (two-colouring by BFS, 300,000 nodes), `flood` (BFS flood fill, 2,000²), `maze` (carved by DFS with a stack, solved by BFS, 500²) |
| Text | `levenshtein` (20,000 pairs of 30–60 letters), `kmp` (8 patterns in 4 MiB, overlapping), `utf8` (20,000 documents, strict validation; Python's decoder is the reference), `aho` (Aho-Corasick, 45 patterns over 4 MiB in 64 pieces), `diff` (Myers, 1,000 pairs of files), `trie` (200,000 words in, 200,000 looked up), `wordfreq` (1,000,000 words: split, FNV-1a, sort, count), `zalgo` (the Z-array of 4,000,000 letters), `manacher` (palindromes in 2,000,000 letters), `anagram` (500,000 words grouped by their letters: one number a word, sorted, runs counted), `roman` (1,000,000 numbers as Roman numerals and back), `soundex` (1,000,000 names), `translit` (8,000,000 characters mapped one by one and joined), `wordwrap` (2,000,000 words at 72 columns, against `textwrap`), `xmltags` (300,000 elements, depth by `trail(+)`; against `ElementTree`), `markdown` (400,000 lines; against `re`), `template` (300,000 renders), `lisp` (an s-expression evaluator, 50,000 expressions) |
| Interpreters | `brainf` (a Brainf**k interpreter, 15.8 million instructions), `vm` (a stack bytecode VM, 7.6 million instructions) |
| Compression and encoding | `rle` (8 MiB, run-length), `base64` (6 MiB, encode and decode), `lz77` (512 KiB, greedy LZ77 and its decoder; the reference in `bench/lz77/ref.py`), `huffman` (256 KiB, canonical codes, bit packing and decoding), `bwt` (256 KiB in 8 KiB blocks: the Burrows-Wheeler transform by prefix doubling, move-to-front and the inverse), `varint` (4,000,000 numbers as zigzag LEB128 deltas and back), `bitpack` (8,000,000 13-bit values into 64-bit words and back, both one parallel map), `lzw` (4,000,000 bytes, 12-bit codes, and back), `base32` (4,000,000 bytes, RFC 4648, both ways one parallel map; against `base64`), `deflate` (2,930,004 bytes of words through `compress::zlib` at level 6 and `compress::gzip` at level 1, and back; C and Rust hold the same DEFLATE code, Python's zlib is the reference) |
| Numbers and simulations | `sieve` (primes below 100,000,000, segmented), `montecarlo` (π from 200,000,000 points), `blackscholes` (20,000,000 options), `heat` (a 1,024² plate, 400 steps), `life` (Game of Life, 1,024², 150 generations), `fft` (a polynomial product by FFT, 2^20 points, with `math::fft`; `fft_map` the same with each stage a parallel map), `lu` (LU with partial pivoting of a 1,000 × 1,000 matrix by `linalg::lu`, and a system solved with it; LAPACK through numpy is the reference), `backprop` (the three matrix products of training a layer, `x ⊠ w`, `⍉ x ⊠ h` and `h ⊠ ⍉ w`, 256 × 192 by 192 × 128, 100 steps), `kmeans` (1,000,000 points, 16 clusters, 25 rounds), `bigmul` (two 120,000-digit numbers, schoolbook); results in whole numbers or rounded per element, so they do not depend on the order of a parallel sum, `gauss` (rank and determinant of 500 × 500 matrices modulo a prime), `millerrabin` (primes among 3,000,000 numbers below 2^31), `coprime` (gcds of 16,000,000 pairs), `totient` (Euler's phi up to 10^7 by a sieve), `partitions` (p(n) up to 200,000 by Euler's recurrence), `fibmod` (F(n) mod p for 500,000 n below 10^18), `catalan` (Catalan numbers by convolution), `polyeval` (Horner over 1,000,000 polynomials), `bigfact` (20,000! in limbs of 9 digits), `shuffle` (Fisher-Yates over 10^7), `randwalk` (200,000 walkers × 1,000 steps), `ising` (512² torus, 100 sweeps), `sandpile` (128², toppled until stable), `rule110` (500,000 cells × 1,000 generations), `traffic` (Nagel-Schreckenberg, 200,000 cars × 500 steps), `langton` (Langton's ant, 2 × 10^7 steps) |
| Puzzles and tables | `nqueens` (15 queens, bit masks, 2,279,184 solutions), `knapsack` (0/1, 2,000 items, capacity 100,000, a row per item), `floyd` (Floyd–Warshall, 800 nodes; numpy is the reference), `collatz` (every number below 3,000,000), `tsp` (Held-Karp over 20 cities), `sudoku` (200 puzzles by backtracking), `gridcheck` (400,000 grids checked: rows, columns and boxes each sorted against 1 … 9), `knight` (every knight's tour on 5 × 5: 1,728), `matchain` (matrix-chain order for 600 matrices) |
| Data structures | `bloom` (a Bloom filter, 8 MiB, 1,000,000 keys in, 2,000,000 lookups), `hashmap` (open addressing, 1,000,000 inserts, 2,000,000 lookups), `mapcount` (the language's own map `[i64: i64]`: 2,000,000 counts, 1,000,000 lookups), `heap` (a binary heap: 1,000,000 pushes and pops), `fenwick` (a Fenwick tree: 1,000,000 updates, 2,000,000 prefix sums), `lru` (an LRU cache as a linked list through arrays, 4,000,000 accesses), `rangemin` (a sparse table, 4,000,000 range-minimum queries), `intervals` (2,000,000 intervals merged: groups from a `trail(⌈)`), `bitset` (Jaccard sizes of 4,950 pairs of 2^20-bit sets) |
| Images | `histeq` (histogram equalization, six 3840×2160 frames), `rotate` (90° turns, six 3840×2160 frames, four each), `dither` (Floyd–Steinberg, 24 frames of 1280×720), `integral` (a summed-area table of 2048×2048 by two `trail(+)` scans, 8,000,000 box sums); `filters` (box, Gaussian, Sobel, median, bilateral) is above, `filters_stencil` (the same five filters written with `⌺` and no index into the image), `dct` (the JPEG 8 × 8 DCT in fixed point over ten 1080p frames) |
| Sorting and searching | `radix` (LSD radix sort, 8,000,000 32-bit keys, four passes of 8 bits), `bsearch` (1,000,000 sorted keys, 4,000,000 lower-bound lookups), `select` (quickselect: five percentiles of 20,000,000 values); `sort` (the built-in) is above |
| Dynamic programming | `lcs` (longest common subsequence of two 20,000-letter sequences, each row a map and `trail(⌈)`), `coins` (ways to make change: 30 coins, amounts up to 3,000,000), `lis` (longest increasing subsequence of 4,000,000 values, patience sorting); `knapsack`, `levenshtein` and `floyd` are above |
| Servers | `http_route` (a JSON API: `GET /users/{id}`, 400,000 requests with varying ids, 1 in 16 a 404), `http_echo` (`POST /echo` with 16-400-byte bodies answered in upper case); each with its own load generator that checks every answer, as `http` does |
| Geometry | `hull` (Andrew's monotone chain over 2,000,000 points, the chains as stacks), `pip` (1,000,000 points against a 500-vertex polygon, ray casting in exact integers), `segments` (8,000 segments, every pair tested by orientations) |

## Building the suite, step by step

### Step 1: Harness ✅
* Create a `bench/` directory with one folder per benchmark, each holding `main.mim`, `main.c`, `main.rs` and an `expected.txt`. (Go versions were dropped before 0.4.0: C and Rust are the comparison.)
* `bench/run.sh`:
  * builds every version;
  * checks each output against `expected.txt`;
  * runs the warm-up plus 5 timed runs, single-core and all cores;
  * writes `bench/results.md`.
* Start with benchmarks 1, 3, 5 and 7, which need no language features beyond today's.

**Done when:** `bench/run.sh` prints a table with C ratios on this machine. Done: the runner is `bench/run.py` (`python3 bench/run.py [names…] [--runs N]`), and it writes `bench/results.md`.

### Step 2: CI
* Run the suite on every merge to `main`, on fixed hardware: Linux x86-64 and macOS arm64.
* Fail CI when any benchmark slows down beyond its tolerance against the compiler the change goes into (rule 8).
* Publish `bench/results.md` as a build artifact.

**Done when:** a deliberate slowdown makes CI fail.

### Step 3: Static types and unboxed scalars (M3 step 2)
* This closes today's biggest gap; see the baseline below.

**Done when:** `fib` single-core is within **1.5× of C**.

### Step 4: Loop words and fusion (M3 steps 5 and 7)
* Benchmarks 2, 5 and 6 come online.

**Done when:** fused `sum-of-squares` makes one pass over memory, at least 2× faster than unfused.

### Step 5: Data and strings (M3 step 3)
* Benchmarks 8 and 9 come online.

**Done when:** `json` is within 2× of the fastest C parser written in the same plain style.

### Step 6: SIMD and GPU (M4)
* `mandelbrot`, `matmul` and `sum-of-squares` get explicit SIMD widths.
* Large arrays are offloaded to the GPU.

**Done when:** all-core scores beat C on 3, 4 and 5.

### Step 7: Networking and UI (M3 step 9, then M5/M6)
* Benchmarks 10 and 11 come online.

**Done when:** `http` requests/s is within 1.2× of the fastest Rust server, and `ui` frame time is under 16 ms.

## Targets

| Benchmark group | Single-core (vs C) | All cores (vs C) |
|---|---|---|
| Scalar (1, 2) | ≤ 1.5× | < 1.0× (faster than C) |
| Data-parallel (3–7) | ≤ 1.2× | ≤ 0.3× |
| Structures (8, 9) | ≤ 2.0× | ≤ 1.0× |
| I/O and UI (10, 11) | not applicable | within 1.2× of the best Rust result |

## Current results (measured)

### The held-out set, first measurement (0.4.3-dev, 2026-11-24)

The held-out set (`bench/heldout/`, docs/versions.md stage 0.4): 40 programs written plainly from a task list by an agent that had only the tutorial, never the compiler or the corpus, and never used to tune anything. Measured on the CI machines by `heldout.yml` (run 45307776528), in Mimic and C, each run stopped past 4 GB or 5 minutes. This is the honest baseline the corpus could not give: it measures code written the way a newcomer writes it, which the corpus, written around known slow spots, flatters.

| | Linux x86-64 | macOS arm64 | Windows x86-64 |
|---|---|---|---|
| Programs that run (all with the right output) | 15 of 40 | 15 of 40 | 15 of 40 |
| Over 4 GB of memory | 20 | 18 | 20 |
| Crashed (a segmentation fault; most likely the stack, in deep recursion) | 4 | 6 | 4 |
| Over 5 minutes | 1 | 1 | 1 |
| Mimic on one core against C, geometric mean of those that run | 9.02× | 8.49× | 10.03× |

Within reach of C or faster: `mandel` (0.30–0.59×, 0.10–0.25× on all cores), `gcdsum`, `perfect`, `digitsum`, `primes`, `linkedlist` (0.9–2.8×). Far behind: `bigfactorial` 508–3,242×, `life` 117–360×, `nqueens` 116–263×, `dijkstra` 47–143×, `polynomial`, `bst`, `editdistance`, `particles`, `knapsack` 4–17×.

Most failures share one cause: a list built by `push` in a function that calls itself (`gen(n - 1, y, push(acc, v))`, the way every program makes its input) is copied at every step when its elements are not `i64` (strings, floats, records), and each copy stays alive in its call's frame, so time and memory grow with the square of the length; deep recursion of that shape most likely also overflows the stack (the crashes). These and the other slow spots are in docs/gaps.md, each with the 0.4 step that closes it; stage 0.4 closes when the held-out set is within 1.5× of C on one core (geometric mean), with no program above 3×.

### The whole corpus on CI machines (0.4.9, 2027-01-01)

All benchmarks of the corpus on GitHub's CI machines, run [53053256226](https://github.com/mimiccodes/mimic/actions/runs/53053256226): best of 5 runs after a warm-up; each ratio is to C (below 1.0 is faster than C). C and Rust run their sequential versions on one core; Rust + Rayon is the parallel Rust version, where there is one.

Against 0.4.8 (the same kind of machines, [phase pages](https://github.com/mimiccodes/mimic/tree/bench/phases/0.4.8)), Mimic's ratio to C, geometric mean over every benchmark measured in both:

| System | 0.4.8, 1 core | 0.4.9, 1 core | 0.4.8, all cores | 0.4.9, all cores |
|---|---|---|---|---|
| Linux x86-64 | 1.10× | 1.18× | 0.74× | 0.78× |
| macOS arm64 | 1.22× | 1.17× | 0.83× | 0.77× |
| Windows x86-64 | 1.19× | 1.17× | 0.82× | 0.81× |

Mimic is closer to C on macOS and Windows. The machines differ from 0.4.8's: on Linux an Intel Xeon Platinum 8370C where 0.4.8's was an AMD EPYC 9V45 (Zen 5), on Windows an AMD Family 25 (Zen 3) where 0.4.8's was a Family 26 (Zen 5), and this run's macOS machine was slower throughout (`radix` 1.65× → 2.07× C with no change in its code), so changes of a few tenths between the two runs are the machines more than the compiler; counted on one kind (valgrind, one core, the speed gate of the release), the corpus runs 7.2% fewer instructions than 0.4.8. Faster by more than 10% (Mimic's ratio to C on one core) on all three systems: `brainf`, `matchain`, `vm`. `intervals` and `semver` read slower by more than 10% on all three, but timed in turns on one machine (probe [53070355437](https://github.com/mimiccodes/mimic/actions/runs/53070355437), one core) 0.4.9 is within 3% of 0.4.8 for both on Linux, macOS and Windows: not a regression. No benchmark is new in 0.4.9.

The held-out set on 0.4.9, on a dedicated AWS machine (run [52978543770](https://github.com/mimiccodes/mimic/actions/runs/52978543770)): Mimic on one core against C, geometric mean 1.18× (0.4.8: 1.22×). The slowest: `brackets` 2.18×. The step's targets (at most 1.3×, no program above 2.5×) are met.

**Linux x86-64** (Intel(R) Xeon(R) Platinum 8370C CPU @ 2.80GHz, Linux 7.0.0-1020-azure, 4 cores, load average 2.1 at the end)

| Benchmark | C | Rust | Mimic, 1 core | Rust + Rayon, all cores | Mimic, all cores |
|---|---|---|---|---|---|
| adler32 | 0.030 s | 0.031 s (1.01×) | 0.029 s (0.94×) | — | 0.028 s (0.93×) |
| aho | 0.022 s | 0.021 s (0.95×) | 0.066 s (2.94×) | — | 0.101 s (4.51×) |
| anagram | 0.070 s | 0.060 s (0.87×) | 0.079 s (1.13×) | — | 0.066 s (0.95×) |
| backprop | 0.325 s | — | 0.183 s (0.56×) | — | 0.138 s (0.43×) |
| base32 | 0.016 s | 0.026 s (1.67×) | 0.025 s (1.57×) | — | 0.016 s (0.98×) |
| base64 | 0.021 s | 0.020 s (0.96×) | 0.050 s (2.40×) | — | 0.030 s (1.46×) |
| bellman | 0.019 s | 0.023 s (1.19×) | 0.071 s (3.77×) | — | 0.038 s (1.98×) |
| bfs | 0.029 s | 0.046 s (1.59×) | 0.062 s (2.15×) | — | 0.047 s (1.64×) |
| bigfact | 0.183 s | 0.188 s (1.03×) | 0.174 s (0.95×) | — | 0.175 s (0.96×) |
| bigmul | 0.202 s | 0.201 s (0.99×) | 0.207 s (1.02×) | — | 0.100 s (0.50×) |
| bipartite | 0.024 s | 0.066 s (2.73×) | 0.047 s (1.94×) | — | 0.030 s (1.23×) |
| bitpack | 0.077 s | 0.054 s (0.70×) | 0.059 s (0.77×) | — | 0.036 s (0.47×) |
| bitset | 0.036 s | 0.036 s (0.98×) | 0.030 s (0.83×) | — | 0.016 s (0.43×) |
| blackscholes | 1.340 s | 0.820 s (0.61×) | 1.415 s (1.06×) | — | 0.553 s (0.41×) |
| bloom | 0.068 s | 0.070 s (1.03×) | 0.071 s (1.04×) | — | 0.058 s (0.85×) |
| brainf | 0.027 s | 0.024 s (0.90×) | 0.018 s (0.66×) | — | 0.018 s (0.66×) |
| bsearch | 0.915 s | 0.742 s (0.81×) | 0.741 s (0.81×) | — | 0.208 s (0.23×) |
| bwt | 0.151 s | 0.053 s (0.35×) | 0.103 s (0.68×) | — | 0.044 s (0.29×) |
| catalan | 0.195 s | 0.295 s (1.51×) | 0.160 s (0.82×) | — | 0.174 s (0.89×) |
| chacha20 | 0.018 s | 0.023 s (1.28×) | 0.044 s (2.45×) | — | 0.021 s (1.20×) |
| coins | 0.178 s | 0.167 s (0.94×) | 0.257 s (1.44×) | — | 0.255 s (1.43×) |
| collatz | 0.360 s | 0.277 s (0.77×) | 0.295 s (0.82×) | — | 0.108 s (0.30×) |
| components | 0.019 s | 0.028 s (1.48×) | 0.021 s (1.13×) | — | 0.020 s (1.06×) |
| coprime | 0.475 s | 0.494 s (1.04×) | 0.519 s (1.09×) | — | 0.172 s (0.36×) |
| crc32 | 0.025 s | 0.025 s (1.00×) | 0.023 s (0.92×) | — | 0.023 s (0.91×) |
| crc64 | 0.025 s | 0.026 s (1.01×) | 0.024 s (0.93×) | — | 0.023 s (0.92×) |
| csv | 0.074 s | 0.058 s (0.79×) | 0.179 s (2.43×) | — | 0.111 s (1.50×) |
| dct | 0.454 s | 0.220 s (0.48×) | 0.365 s (0.80×) | — | 0.186 s (0.41×) |
| deflate | 0.237 s | 0.302 s (1.27×) | 0.276 s (1.16×) | — | 0.264 s (1.11×) |
| diff | 0.050 s | 0.068 s (1.36×) | 0.085 s (1.72×) | — | 0.043 s (0.86×) |
| dither | 0.177 s | 0.148 s (0.83×) | 0.232 s (1.31×) | — | 0.092 s (0.52×) |
| expr | 0.136 s | 0.098 s (0.72×) | 0.181 s (1.33×) | — | 0.108 s (0.79×) |
| fenwick | 0.097 s | 0.083 s (0.85×) | 0.107 s (1.10×) | — | 0.074 s (0.76×) |
| fft | 0.270 s | 0.280 s (1.04×) | 0.163 s (0.60×) | — | 0.118 s (0.44×) |
| fft_map | 0.273 s | 0.269 s (0.98×) | 0.847 s (3.10×) | — | 0.341 s (1.25×) |
| fib | 0.102 s | 0.107 s (1.06×) | 0.101 s (1.00×) | 0.057 s (0.56×) | 0.058 s (0.57×) |
| fibmod | 0.318 s | 0.308 s (0.97×) | 0.247 s (0.78×) | — | 0.071 s (0.22×) |
| filters | 0.369 s | 0.187 s (0.51×) | 0.160 s (0.43×) | 0.147 s (0.40×) | 0.077 s (0.21×) |
| filters_stencil | 0.370 s | 0.187 s (0.51×) | 0.129 s (0.35×) | — | 0.069 s (0.19×) |
| flood | 0.125 s | 0.133 s (1.06×) | 0.128 s (1.03×) | — | 0.121 s (0.97×) |
| floyd | 0.259 s | 0.154 s (0.60×) | 0.307 s (1.19×) | — | 0.172 s (0.66×) |
| fnv1a | 0.015 s | 0.015 s (1.00×) | 0.013 s (0.87×) | — | 0.013 s (0.85×) |
| gauss | 0.314 s | 0.321 s (1.02×) | 0.199 s (0.63×) | — | 0.127 s (0.40×) |
| gridcheck | 0.157 s | 0.127 s (0.81×) | 0.162 s (1.03×) | — | 0.162 s (1.03×) |
| hashmap | 0.114 s | 0.110 s (0.96×) | 0.114 s (1.00×) | — | 0.078 s (0.69×) |
| headers | 0.135 s | 0.144 s (1.07×) | 0.134 s (0.99×) | — | 0.075 s (0.55×) |
| heap | 0.151 s | 0.152 s (1.01×) | 0.189 s (1.26×) | — | 0.189 s (1.26×) |
| heat | 0.312 s | 0.672 s (2.16×) | 1.155 s (3.71×) | — | 0.632 s (2.03×) |
| histeq | 0.166 s | 0.090 s (0.54×) | 0.118 s (0.71×) | — | 0.064 s (0.39×) |
| http | 0.272 s | 0.538 s (1.98×) | 0.444 s (1.63×) | — | 0.371 s (1.36×) |
| http_echo | 0.429 s | 0.888 s (2.07×) | 0.612 s (1.43×) | — | 0.557 s (1.30×) |
| http_parse | 0.061 s | 0.059 s (0.96×) | 0.142 s (2.32×) | — | 0.117 s (1.91×) |
| http_route | 0.413 s | 0.711 s (1.72×) | 0.597 s (1.44×) | — | 0.552 s (1.33×) |
| huffman | 0.005 s | 0.005 s (1.07×) | 0.010 s (2.19×) | — | 0.013 s (2.92×) |
| hull | 0.467 s | 0.134 s (0.29×) | 0.204 s (0.44×) | — | 0.137 s (0.29×) |
| ini | 0.064 s | 0.092 s (1.43×) | 0.226 s (3.54×) | — | 0.176 s (2.75×) |
| integral | 0.359 s | 0.348 s (0.97×) | 0.517 s (1.44×) | — | 0.234 s (0.65×) |
| intervals | 0.291 s | 0.115 s (0.39×) | 0.120 s (0.41×) | — | 0.058 s (0.20×) |
| ising | 0.179 s | 0.174 s (0.97×) | 0.131 s (0.73×) | — | 0.079 s (0.44×) |
| json | 0.299 s | 0.232 s (0.77×) | 0.205 s (0.68×) | — | 0.180 s (0.60×) |
| kmeans | 0.746 s | 0.843 s (1.13×) | 0.949 s (1.27×) | — | 0.398 s (0.53×) |
| kmp | 0.100 s | 0.056 s (0.57×) | 0.106 s (1.06×) | — | 0.120 s (1.20×) |
| knapsack | 0.120 s | 0.120 s (1.00×) | 0.087 s (0.72×) | — | 0.090 s (0.75×) |
| knight | 0.468 s | 0.656 s (1.40×) | 1.021 s (2.18×) | — | 0.482 s (1.03×) |
| langton | 0.186 s | 0.171 s (0.92×) | 0.155 s (0.83×) | — | 0.155 s (0.83×) |
| lcs | 1.379 s | 1.039 s (0.75×) | 0.361 s (0.26×) | — | 0.362 s (0.26×) |
| levenshtein | 0.078 s | 0.062 s (0.80×) | 0.149 s (1.92×) | — | 0.063 s (0.81×) |
| life | 0.629 s | 0.757 s (1.20×) | 1.939 s (3.08×) | — | 0.715 s (1.14×) |
| lis | 0.258 s | 0.244 s (0.95×) | 0.110 s (0.43×) | — | 0.109 s (0.42×) |
| lisp | 0.158 s | 0.129 s (0.82×) | 0.191 s (1.21×) | — | 0.110 s (0.69×) |
| lru | 0.028 s | 0.029 s (1.04×) | 0.040 s (1.39×) | — | 0.040 s (1.43×) |
| lu | 0.115 s | 0.115 s (1.01×) | 0.057 s (0.50×) | — | 0.039 s (0.34×) |
| lz77 | 0.003 s | 0.003 s (1.06×) | 0.009 s (3.55×) | — | 0.009 s (3.46×) |
| lzw | 0.058 s | 0.058 s (1.00×) | 0.070 s (1.21×) | — | 0.060 s (1.05×) |
| manacher | 0.047 s | 0.054 s (1.15×) | 0.048 s (1.03×) | — | 0.042 s (0.90×) |
| mandelbrot | 0.627 s | 0.777 s (1.24×) | 0.184 s (0.29×) | 0.233 s (0.37×) | 0.057 s (0.09×) |
| mapcount | 0.060 s | 0.108 s (1.80×) | 0.110 s (1.85×) | — | 0.092 s (1.54×) |
| markdown | 0.107 s | 0.183 s (1.71×) | 0.418 s (3.90×) | — | 0.226 s (2.11×) |
| matchain | 0.078 s | 0.078 s (0.99×) | 0.076 s (0.96×) | — | 0.047 s (0.59×) |
| matmul | 0.304 s | 0.309 s (1.01×) | 0.071 s (0.23×) | 0.643 s (2.11×) | 0.038 s (0.12×) |
| maze | 0.017 s | 0.023 s (1.38×) | 0.020 s (1.22×) | — | 0.020 s (1.18×) |
| md5 | 0.026 s | 0.027 s (1.01×) | 0.027 s (1.01×) | — | 0.025 s (0.95×) |
| millerrabin | 0.825 s | 0.899 s (1.09×) | 1.268 s (1.54×) | — | 0.413 s (0.50×) |
| montecarlo | 0.260 s | 0.271 s (1.04×) | 0.260 s (1.00×) | — | 0.114 s (0.44×) |
| mst | 0.175 s | 0.067 s (0.38×) | 0.096 s (0.55×) | — | 0.066 s (0.38×) |
| murmur3 | 0.008 s | 0.008 s (1.03×) | 0.007 s (0.87×) | — | 0.006 s (0.81×) |
| nbody | 0.073 s | 0.083 s (1.14×) | 0.070 s (0.96×) | — | 0.070 s (0.96×) |
| nqueens | 1.288 s | 1.319 s (1.02×) | 1.376 s (1.07×) | — | 0.496 s (0.39×) |
| numparse | 0.208 s | 0.297 s (1.43×) | 0.247 s (1.19×) | — | 0.215 s (1.03×) |
| pagerank | 0.105 s | 0.057 s (0.54×) | 0.102 s (0.97×) | — | 0.047 s (0.44×) |
| partitions | 0.106 s | 0.095 s (0.89×) | 0.102 s (0.96×) | — | 0.103 s (0.97×) |
| paths | 0.057 s | 0.063 s (1.10×) | 0.065 s (1.14×) | 0.040 s (0.70×) | 0.065 s (1.14×) |
| pip | 0.510 s | 2.165 s (4.25×) | 0.619 s (1.21×) | — | 0.380 s (0.75×) |
| polyeval | 0.126 s | 0.143 s (1.14×) | 0.130 s (1.03×) | — | 0.045 s (0.36×) |
| prefix_sum | 0.335 s | 0.385 s (1.15×) | 0.167 s (0.50×) | 0.210 s (0.63×) | 0.101 s (0.30×) |
| qoi | 0.028 s | 0.035 s (1.24×) | 0.048 s (1.69×) | 0.028 s (1.01×) | 0.034 s (1.20×) |
| radix | 0.278 s | 0.277 s (1.00×) | 0.379 s (1.37×) | — | 0.331 s (1.19×) |
| randwalk | 0.190 s | 0.193 s (1.01×) | 0.219 s (1.16×) | — | 0.099 s (0.52×) |
| rangemin | 0.371 s | 0.377 s (1.02×) | 0.362 s (0.97×) | — | 0.183 s (0.49×) |
| records | 0.046 s | 0.099 s (2.16×) | 0.018 s (0.39×) | 0.060 s (1.30×) | 0.010 s (0.21×) |
| regex | 0.052 s | 0.064 s (1.24×) | 0.062 s (1.20×) | — | 0.032 s (0.62×) |
| rle | 0.023 s | 0.022 s (0.94×) | 0.054 s (2.33×) | — | 0.047 s (2.04×) |
| roman | 0.069 s | 0.179 s (2.58×) | 0.178 s (2.56×) | — | 0.074 s (1.07×) |
| rotate | 0.351 s | 0.452 s (1.29×) | 0.319 s (0.91×) | — | 0.167 s (0.48×) |
| rule110 | 0.384 s | 0.561 s (1.46×) | 1.734 s (4.52×) | — | 0.928 s (2.42×) |
| sandpile | 0.241 s | 0.737 s (3.05×) | 0.701 s (2.90×) | — | 0.701 s (2.90×) |
| scale | 0.227 s | 0.511 s (2.25×) | 0.224 s (0.98×) | 0.367 s (1.61×) | 0.106 s (0.47×) |
| segments | 0.116 s | 0.124 s (1.07×) | 0.147 s (1.26×) | — | 0.082 s (0.70×) |
| select | 1.045 s | 1.384 s (1.32×) | 1.026 s (0.98×) | — | 0.460 s (0.44×) |
| semver | 0.298 s | 0.319 s (1.07×) | 0.447 s (1.50×) | — | 0.261 s (0.87×) |
| sha1 | 0.015 s | 0.017 s (1.08×) | 0.022 s (1.44×) | — | 0.022 s (1.43×) |
| sha256 | 0.011 s | 0.011 s (1.03×) | 0.016 s (1.51×) | — | 0.016 s (1.53×) |
| shuffle | 0.156 s | 0.164 s (1.05×) | 0.127 s (0.82×) | — | 0.117 s (0.75×) |
| sieve | 0.194 s | 0.227 s (1.17×) | 0.573 s (2.95×) | — | 0.279 s (1.44×) |
| siphash | 0.041 s | 0.041 s (1.00×) | 0.022 s (0.54×) | — | 0.011 s (0.26×) |
| sort | 0.734 s | 0.247 s (0.34×) | 0.390 s (0.53×) | 0.156 s (0.21×) | 0.200 s (0.27×) |
| soundex | 0.236 s | 0.167 s (0.71×) | 0.240 s (1.02×) | — | 0.155 s (0.66×) |
| sudoku | 0.263 s | 0.341 s (1.30×) | 0.593 s (2.26×) | — | 0.403 s (1.53×) |
| sum_of_squares | 0.031 s | 0.060 s (1.94×) | 0.015 s (0.49×) | 0.042 s (1.38×) | 0.008 s (0.27×) |
| template | 0.085 s | 0.164 s (1.93×) | 0.255 s (3.00×) | — | 0.192 s (2.26×) |
| tokenize | 0.036 s | 0.031 s (0.87×) | 0.044 s (1.24×) | — | 0.024 s (0.66×) |
| topo | 0.029 s | 0.052 s (1.79×) | 0.065 s (2.23×) | — | 0.044 s (1.50×) |
| totient | 0.308 s | 0.311 s (1.01×) | 0.305 s (0.99×) | — | 0.296 s (0.96×) |
| traffic | 0.271 s | 0.968 s (3.57×) | 0.463 s (1.71×) | — | 0.267 s (0.99×) |
| translit | 0.030 s | 0.037 s (1.23×) | 0.052 s (1.72×) | — | 0.050 s (1.65×) |
| tree | 0.479 s | 0.563 s (1.18×) | 0.279 s (0.58×) | 0.490 s (1.02×) | 0.124 s (0.26×) |
| trie | 0.044 s | 0.040 s (0.90×) | 0.069 s (1.55×) | — | 0.045 s (1.02×) |
| tsp | 0.214 s | 0.384 s (1.80×) | 0.699 s (3.27×) | — | 0.321 s (1.50×) |
| ui | — | — | 0.042 s | — | 0.035 s |
| url | 0.091 s | 0.105 s (1.15×) | 0.248 s (2.71×) | — | 0.137 s (1.50×) |
| utf8 | 0.058 s | 0.068 s (1.17×) | 0.076 s (1.32×) | — | 0.029 s (0.50×) |
| varint | 0.066 s | 0.075 s (1.13×) | 0.091 s (1.36×) | — | 0.079 s (1.19×) |
| vm | 0.013 s | 0.018 s (1.36×) | 0.014 s (1.04×) | — | 0.014 s (1.06×) |
| wordfreq | 0.146 s | 0.060 s (0.41×) | 0.181 s (1.24×) | — | 0.145 s (1.00×) |
| wordwrap | 0.041 s | 0.194 s (4.77×) | 0.174 s (4.27×) | — | 0.179 s (4.38×) |
| xmltags | 0.057 s | 0.053 s (0.93×) | 0.228 s (3.97×) | — | 0.166 s (2.88×) |
| xxhash32 | 0.008 s | 0.007 s (0.95×) | 0.007 s (0.89×) | — | 0.007 s (0.86×) |
| xxhash64 | 0.007 s | 0.010 s (1.58×) | 0.007 s (1.02×) | — | 0.007 s (0.99×) |
| zalgo | 0.033 s | 0.041 s (1.25×) | 0.037 s (1.12×) | — | 0.027 s (0.83×) |

How this was measured: 2026-12-31 23:31 UTC, a GitHub-hosted runner (shared), Intel(R) Xeon(R) Platinum 8370C CPU @ 2.80GHz, 4 cores, 15.6 GB of memory, Linux 7.0.0-1020-azure (#21~24.04.2-Ubuntu SMP PREEMPT Tue Nov 10 01:36:36 UTC 2026); commit 5cc1e455c702, mimic 0.4.9 (5cc1e455c, LLVM 23.1.4); C: clang version 23.1.4, -O3 -march=native; Rust: rustc 1.101.0 (4fe83d837 2026-12-22), -C opt-level=3 -C target-cpu=native; best of 5 runs after a warm-up; Python 3.12.3 for the runner.

**macOS arm64** (Apple M1 (Virtual), Darwin 24.6.0, 3 cores, load average 3.4 at the end)

| Benchmark | C | Rust | Mimic, 1 core | Rust + Rayon, all cores | Mimic, all cores |
|---|---|---|---|---|---|
| adler32 | 0.029 s | 0.033 s (1.15×) | 0.044 s (1.51×) | — | 0.043 s (1.48×) |
| aho | 0.025 s | 0.023 s (0.94×) | 0.054 s (2.17×) | — | 0.070 s (2.83×) |
| anagram | 0.040 s | 0.042 s (1.06×) | 0.056 s (1.41×) | — | 0.043 s (1.07×) |
| backprop | 0.421 s | — | 0.173 s (0.41×) | — | 0.104 s (0.25×) |
| base32 | 0.014 s | 0.020 s (1.50×) | 0.024 s (1.78×) | — | 0.011 s (0.80×) |
| base64 | 0.014 s | 0.014 s (1.05×) | 0.034 s (2.52×) | — | 0.019 s (1.38×) |
| bellman | 0.017 s | 0.020 s (1.16×) | 0.051 s (3.04×) | — | 0.023 s (1.36×) |
| bfs | 0.015 s | 0.023 s (1.50×) | 0.032 s (2.09×) | — | 0.022 s (1.42×) |
| bigfact | 0.276 s | 0.288 s (1.04×) | 0.471 s (1.70×) | — | 0.482 s (1.74×) |
| bigmul | 0.312 s | 0.325 s (1.04×) | 0.312 s (1.00×) | — | 0.111 s (0.35×) |
| bipartite | 0.014 s | 0.040 s (2.78×) | 0.045 s (3.10×) | — | 0.040 s (2.77×) |
| bitpack | 0.037 s | 0.028 s (0.76×) | 0.039 s (1.04×) | — | 0.025 s (0.68×) |
| bitset | 0.046 s | 0.047 s (1.03×) | 0.045 s (0.99×) | — | 0.019 s (0.41×) |
| blackscholes | 0.637 s | 0.704 s (1.11×) | 0.819 s (1.29×) | — | 0.295 s (0.46×) |
| bloom | 0.039 s | 0.038 s (0.97×) | 0.091 s (2.32×) | — | 0.062 s (1.59×) |
| brainf | 0.022 s | 0.025 s (1.16×) | 0.018 s (0.84×) | — | 0.018 s (0.83×) |
| bsearch | 0.432 s | 0.349 s (0.81×) | 0.289 s (0.67×) | — | 0.101 s (0.23×) |
| bwt | 0.154 s | 0.047 s (0.30×) | 0.101 s (0.66×) | — | 0.041 s (0.26×) |
| catalan | 0.186 s | 0.204 s (1.10×) | 0.121 s (0.65×) | — | 0.144 s (0.77×) |
| chacha20 | 0.020 s | 0.026 s (1.30×) | 0.036 s (1.83×) | — | 0.022 s (1.11×) |
| coins | 0.142 s | 0.138 s (0.97×) | 0.145 s (1.02×) | — | 0.160 s (1.13×) |
| collatz | 0.466 s | 0.478 s (1.03×) | 0.466 s (1.00×) | — | 0.172 s (0.37×) |
| components | 0.018 s | 0.019 s (1.08×) | 0.020 s (1.15×) | — | 0.020 s (1.11×) |
| coprime | 0.376 s | 0.345 s (0.92×) | 0.373 s (0.99×) | — | 0.131 s (0.35×) |
| crc32 | 0.027 s | 0.028 s (1.04×) | 0.029 s (1.09×) | — | 0.029 s (1.08×) |
| crc64 | 0.029 s | 0.030 s (1.02×) | 0.029 s (0.98×) | — | 0.027 s (0.92×) |
| csv | 0.080 s | 0.057 s (0.71×) | 0.137 s (1.72×) | — | 0.069 s (0.86×) |
| dct | 0.152 s | 0.188 s (1.24×) | 0.319 s (2.10×) | — | 0.141 s (0.93×) |
| deflate | 0.200 s | 0.264 s (1.32×) | 0.220 s (1.10×) | — | 0.192 s (0.96×) |
| diff | 0.044 s | 0.061 s (1.39×) | 0.077 s (1.75×) | — | 0.027 s (0.62×) |
| dither | 0.163 s | 0.153 s (0.94×) | 0.211 s (1.29×) | — | 0.092 s (0.56×) |
| expr | 0.098 s | 0.098 s (1.00×) | 0.175 s (1.78×) | — | 0.061 s (0.62×) |
| fenwick | 0.087 s | 0.073 s (0.83×) | 0.076 s (0.87×) | — | 0.048 s (0.54×) |
| fft | 0.147 s | 0.164 s (1.11×) | 0.103 s (0.70×) | — | 0.064 s (0.43×) |
| fft_map | 0.146 s | 0.152 s (1.04×) | 0.393 s (2.69×) | — | 0.212 s (1.45×) |
| fib | 0.127 s | 0.134 s (1.05×) | 0.131 s (1.03×) | 0.046 s (0.36×) | 0.047 s (0.37×) |
| fibmod | 0.314 s | 0.306 s (0.98×) | 0.228 s (0.73×) | — | 0.081 s (0.26×) |
| filters | 0.185 s | 0.192 s (1.04×) | 0.112 s (0.60×) | 0.090 s (0.49×) | 0.041 s (0.22×) |
| filters_stencil | 0.184 s | 0.192 s (1.04×) | 0.111 s (0.60×) | — | 0.043 s (0.23×) |
| flood | 0.081 s | 0.090 s (1.12×) | 0.092 s (1.14×) | — | 0.087 s (1.08×) |
| floyd | 0.333 s | 0.149 s (0.45×) | 0.116 s (0.35×) | — | 0.099 s (0.30×) |
| fnv1a | 0.018 s | 0.017 s (0.93×) | 0.017 s (0.93×) | — | 0.016 s (0.88×) |
| gauss | 0.201 s | 0.209 s (1.04×) | 0.219 s (1.09×) | — | 0.120 s (0.60×) |
| gridcheck | 0.121 s | 0.117 s (0.96×) | 0.097 s (0.80×) | — | 0.100 s (0.82×) |
| hashmap | 0.063 s | 0.066 s (1.04×) | 0.075 s (1.18×) | — | 0.055 s (0.86×) |
| headers | 0.056 s | 0.060 s (1.08×) | 0.083 s (1.49×) | — | 0.054 s (0.95×) |
| heap | 0.106 s | 0.119 s (1.12×) | 0.129 s (1.22×) | — | 0.135 s (1.27×) |
| heat | 0.422 s | 0.501 s (1.19×) | 0.689 s (1.63×) | — | 0.264 s (0.63×) |
| histeq | 0.117 s | 0.102 s (0.87×) | 0.108 s (0.92×) | — | 0.040 s (0.34×) |
| http | 0.278 s | 0.347 s (1.25×) | 0.445 s (1.60×) | — | 0.434 s (1.56×) |
| http_echo | 0.443 s | 0.550 s (1.24×) | 0.574 s (1.29×) | — | 0.646 s (1.46×) |
| http_parse | 0.087 s | 0.060 s (0.69×) | 0.111 s (1.28×) | — | 0.094 s (1.08×) |
| http_route | 0.413 s | 0.499 s (1.21×) | 0.613 s (1.48×) | — | 0.619 s (1.50×) |
| huffman | 0.005 s | 0.006 s (1.06×) | 0.008 s (1.55×) | — | 0.010 s (1.82×) |
| hull | 0.265 s | 0.096 s (0.36×) | 0.113 s (0.43×) | — | 0.090 s (0.34×) |
| ini | 0.091 s | 0.080 s (0.88×) | 0.191 s (2.10×) | — | 0.108 s (1.19×) |
| integral | 0.210 s | 0.199 s (0.95×) | 0.251 s (1.19×) | — | 0.169 s (0.80×) |
| intervals | 0.229 s | 0.078 s (0.34×) | 0.048 s (0.21×) | — | 0.032 s (0.14×) |
| ising | 0.167 s | 0.167 s (1.00×) | 0.097 s (0.58×) | — | 0.046 s (0.27×) |
| json | 0.232 s | 0.156 s (0.67×) | 0.164 s (0.71×) | — | 0.144 s (0.62×) |
| kmeans | 0.666 s | 0.500 s (0.75×) | 0.716 s (1.08×) | — | 0.490 s (0.74×) |
| kmp | 0.111 s | 0.104 s (0.94×) | 0.137 s (1.24×) | — | 0.144 s (1.30×) |
| knapsack | 0.132 s | 0.127 s (0.96×) | 0.122 s (0.92×) | — | 0.157 s (1.19×) |
| knight | 0.397 s | 0.705 s (1.78×) | 1.007 s (2.54×) | — | 0.414 s (1.04×) |
| langton | 0.137 s | 0.137 s (1.00×) | 0.286 s (2.09×) | — | 0.290 s (2.12×) |
| lcs | 0.958 s | 0.838 s (0.87×) | 0.407 s (0.42×) | — | 0.401 s (0.42×) |
| levenshtein | 0.054 s | 0.067 s (1.24×) | 0.160 s (2.97×) | — | 0.056 s (1.04×) |
| life | 0.557 s | 0.909 s (1.63×) | 1.361 s (2.44×) | — | 0.435 s (0.78×) |
| lis | 0.189 s | 0.094 s (0.50×) | 0.109 s (0.58×) | — | 0.101 s (0.54×) |
| lisp | 0.132 s | 0.106 s (0.80×) | 0.161 s (1.22×) | — | 0.095 s (0.72×) |
| lru | 0.029 s | 0.032 s (1.10×) | 0.036 s (1.24×) | — | 0.035 s (1.23×) |
| lu | 0.099 s | 0.105 s (1.06×) | 0.050 s (0.50×) | — | 0.030 s (0.31×) |
| lz77 | 0.004 s | 0.004 s (1.11×) | 0.009 s (2.09×) | — | 0.008 s (1.98×) |
| lzw | 0.052 s | 0.045 s (0.85×) | 0.058 s (1.10×) | — | 0.048 s (0.92×) |
| manacher | 0.047 s | 0.048 s (1.02×) | 0.038 s (0.81×) | — | 0.035 s (0.75×) |
| mandelbrot | 0.800 s | 0.765 s (0.96×) | 0.445 s (0.56×) | 0.275 s (0.34×) | 0.196 s (0.24×) |
| mapcount | 0.045 s | 0.064 s (1.42×) | 0.064 s (1.42×) | — | 0.072 s (1.59×) |
| markdown | 0.128 s | 0.179 s (1.41×) | 0.362 s (2.84×) | — | 0.183 s (1.43×) |
| matchain | 0.025 s | 0.023 s (0.92×) | 0.022 s (0.87×) | — | 0.024 s (0.96×) |
| matmul | 0.214 s | 0.218 s (1.02×) | 0.040 s (0.19×) | 0.337 s (1.57×) | 0.036 s (0.17×) |
| maze | 0.012 s | 0.023 s (1.89×) | 0.020 s (1.60×) | — | 0.017 s (1.39×) |
| md5 | 0.042 s | 0.032 s (0.76×) | 0.036 s (0.86×) | — | 0.031 s (0.74×) |
| millerrabin | 0.546 s | 0.564 s (1.03×) | 1.379 s (2.52×) | — | 0.562 s (1.03×) |
| montecarlo | 0.332 s | 0.261 s (0.79×) | 0.345 s (1.04×) | — | 0.144 s (0.43×) |
| mst | 0.140 s | 0.059 s (0.42×) | 0.063 s (0.45×) | — | 0.052 s (0.37×) |
| murmur3 | 0.011 s | 0.011 s (1.07×) | 0.012 s (1.17×) | — | 0.011 s (1.03×) |
| nbody | 0.049 s | 0.060 s (1.23×) | 0.040 s (0.83×) | — | 0.040 s (0.83×) |
| nqueens | 1.131 s | 1.128 s (1.00×) | 1.159 s (1.03×) | — | 0.440 s (0.39×) |
| numparse | 0.201 s | 0.247 s (1.23×) | 0.306 s (1.53×) | — | 0.185 s (0.92×) |
| pagerank | 0.081 s | 0.043 s (0.54×) | 0.106 s (1.31×) | — | 0.048 s (0.59×) |
| partitions | 0.072 s | 0.059 s (0.81×) | 0.073 s (1.01×) | — | 0.067 s (0.93×) |
| paths | 0.060 s | 0.059 s (0.98×) | 0.054 s (0.90×) | 0.034 s (0.56×) | 0.060 s (1.00×) |
| pip | 0.458 s | 0.584 s (1.28×) | 0.696 s (1.52×) | — | 0.299 s (0.65×) |
| polyeval | 0.119 s | 0.128 s (1.08×) | 0.122 s (1.03×) | — | 0.052 s (0.44×) |
| prefix_sum | 0.170 s | 0.332 s (1.95×) | 0.154 s (0.91×) | 0.144 s (0.84×) | 0.163 s (0.95×) |
| qoi | 0.027 s | 0.040 s (1.46×) | 0.054 s (1.97×) | 0.025 s (0.94×) | 0.024 s (0.90×) |
| radix | 0.090 s | 0.105 s (1.17×) | 0.187 s (2.07×) | — | 0.162 s (1.80×) |
| randwalk | 0.357 s | 0.331 s (0.93×) | 0.234 s (0.66×) | — | 0.115 s (0.32×) |
| rangemin | 0.221 s | 0.229 s (1.04×) | 0.251 s (1.13×) | — | 0.140 s (0.63×) |
| records | 0.018 s | 0.047 s (2.53×) | 0.012 s (0.63×) | 0.046 s (2.51×) | 0.010 s (0.57×) |
| regex | 0.069 s | 0.076 s (1.10×) | 0.067 s (0.97×) | — | 0.039 s (0.56×) |
| rle | 0.023 s | 0.025 s (1.12×) | 0.058 s (2.55×) | — | 0.050 s (2.21×) |
| roman | 0.075 s | 0.145 s (1.94×) | 0.165 s (2.21×) | — | 0.079 s (1.06×) |
| rotate | 0.272 s | 0.438 s (1.61×) | 0.486 s (1.79×) | — | 0.195 s (0.72×) |
| rule110 | 0.579 s | 0.554 s (0.96×) | 0.811 s (1.40×) | — | 0.562 s (0.97×) |
| sandpile | 0.595 s | 0.821 s (1.38×) | 0.701 s (1.18×) | — | 0.646 s (1.09×) |
| scale | 0.194 s | 0.392 s (2.03×) | 0.188 s (0.97×) | 0.244 s (1.26×) | 0.088 s (0.46×) |
| segments | 0.114 s | 0.207 s (1.81×) | 0.104 s (0.91×) | — | 0.053 s (0.47×) |
| select | 0.937 s | 0.919 s (0.98×) | 0.751 s (0.80×) | — | 0.378 s (0.40×) |
| semver | 0.291 s | 0.256 s (0.88×) | 0.463 s (1.60×) | — | 0.215 s (0.74×) |
| sha1 | 0.023 s | 0.026 s (1.15×) | 0.033 s (1.41×) | — | 0.030 s (1.28×) |
| sha256 | 0.015 s | 0.017 s (1.18×) | 0.019 s (1.29×) | — | 0.018 s (1.24×) |
| shuffle | 0.106 s | 0.106 s (1.00×) | 0.105 s (0.99×) | — | 0.099 s (0.93×) |
| sieve | 0.223 s | 0.256 s (1.15×) | 0.670 s (3.00×) | — | 0.289 s (1.29×) |
| siphash | 0.041 s | 0.041 s (0.99×) | 0.059 s (1.42×) | — | 0.025 s (0.60×) |
| sort | 1.102 s | 0.183 s (0.17×) | 0.118 s (0.11×) | 0.124 s (0.11×) | 0.075 s (0.07×) |
| soundex | 0.206 s | 0.161 s (0.78×) | 0.191 s (0.93×) | — | 0.094 s (0.45×) |
| sudoku | 0.281 s | 0.264 s (0.94×) | 0.684 s (2.43×) | — | 0.428 s (1.52×) |
| sum_of_squares | 0.033 s | 0.047 s (1.41×) | 0.021 s (0.62×) | 0.032 s (0.98×) | 0.012 s (0.35×) |
| template | 0.117 s | 0.173 s (1.48×) | 0.245 s (2.09×) | — | 0.174 s (1.48×) |
| tokenize | 0.041 s | 0.032 s (0.78×) | 0.043 s (1.06×) | — | 0.022 s (0.53×) |
| topo | 0.021 s | 0.045 s (2.16×) | 0.043 s (2.04×) | — | 0.028 s (1.34×) |
| totient | 0.165 s | 0.173 s (1.05×) | 0.199 s (1.21×) | — | 0.213 s (1.29×) |
| traffic | 0.281 s | 0.321 s (1.15×) | 0.275 s (0.98×) | — | 0.247 s (0.88×) |
| translit | 0.024 s | 0.035 s (1.49×) | 0.049 s (2.05×) | — | 0.041 s (1.72×) |
| tree | 0.331 s | 0.408 s (1.23×) | 0.178 s (0.54×) | 0.257 s (0.78×) | 0.077 s (0.23×) |
| trie | 0.026 s | 0.033 s (1.26×) | 0.050 s (1.92×) | — | 0.039 s (1.51×) |
| tsp | 0.153 s | 0.308 s (2.02×) | 0.392 s (2.57×) | — | 0.179 s (1.17×) |
| ui | — | — | 0.032 s | — | 0.034 s |
| url | 0.116 s | 0.090 s (0.77×) | 0.268 s (2.30×) | — | 0.111 s (0.96×) |
| utf8 | 0.057 s | 0.063 s (1.10×) | 0.066 s (1.15×) | — | 0.033 s (0.57×) |
| varint | 0.042 s | 0.049 s (1.19×) | 0.065 s (1.57×) | — | 0.061 s (1.46×) |
| vm | 0.017 s | 0.016 s (0.94×) | 0.018 s (1.08×) | — | 0.018 s (1.05×) |
| wordfreq | 0.087 s | 0.051 s (0.58×) | 0.162 s (1.86×) | — | 0.127 s (1.45×) |
| wordwrap | 0.058 s | 0.137 s (2.35×) | 0.139 s (2.38×) | — | 0.123 s (2.11×) |
| xmltags | 0.079 s | 0.048 s (0.61×) | 0.206 s (2.62×) | — | 0.125 s (1.59×) |
| xxhash32 | 0.008 s | 0.009 s (1.06×) | 0.007 s (0.90×) | — | 0.007 s (0.83×) |
| xxhash64 | 0.007 s | 0.007 s (0.99×) | 0.008 s (1.17×) | — | 0.010 s (1.44×) |
| zalgo | 0.025 s | 0.031 s (1.23×) | 0.028 s (1.10×) | — | 0.026 s (1.04×) |

How this was measured: 2026-12-31 23:29 UTC, a GitHub-hosted runner (shared), Apple M1 (Virtual), 3 cores, 7.0 GB of memory, Darwin 24.6.0 (Darwin Kernel Version 24.6.0: Sun Oct 11 23:44:11 PDT 2026; root:xnu-11417.140.6); commit 5cc1e455c702, mimic 0.4.9 (5cc1e455c, LLVM 23.1.4); C: clang version 23.1.4, -O3 -mcpu=native; Rust: rustc 1.101.0 (4fe83d837 2026-12-22), -C opt-level=3 -C target-cpu=native; best of 5 runs after a warm-up; Python 3.15.3 for the runner.

**Windows x86-64** (AMD64 Family 25 Model 17 Stepping 1, AuthenticAMD, Windows 2025Server, 4 cores, load average 0.0 at the end)

| Benchmark | C | Rust | Mimic, 1 core | Rust + Rayon, all cores | Mimic, all cores |
|---|---|---|---|---|---|
| adler32 | 0.031 s | 0.030 s (0.98×) | 0.030 s (0.99×) | — | 0.031 s (1.01×) |
| aho | 0.030 s | 0.032 s (1.07×) | 0.062 s (2.03×) | — | 0.100 s (3.28×) |
| anagram | 0.050 s | 0.061 s (1.22×) | 0.072 s (1.45×) | — | 0.055 s (1.12×) |
| backprop | 0.192 s | — | 0.181 s (0.94×) | — | 0.116 s (0.60×) |
| base32 | 0.012 s | 0.023 s (1.99×) | 0.023 s (1.93×) | — | 0.017 s (1.46×) |
| base64 | 0.016 s | 0.018 s (1.17×) | 0.045 s (2.88×) | — | 0.033 s (2.13×) |
| bellman | 0.022 s | 0.021 s (0.95×) | 0.067 s (3.09×) | — | 0.035 s (1.63×) |
| bfs | 0.022 s | 0.028 s (1.25×) | 0.050 s (2.28×) | — | 0.037 s (1.69×) |
| bigfact | 0.183 s | 0.175 s (0.95×) | 0.162 s (0.89×) | — | 0.163 s (0.89×) |
| bigmul | 0.143 s | 0.147 s (1.03×) | 0.135 s (0.95×) | — | 0.072 s (0.50×) |
| bipartite | 0.022 s | 0.063 s (2.83×) | 0.035 s (1.57×) | — | 0.026 s (1.14×) |
| bitpack | 0.032 s | 0.028 s (0.89×) | 0.047 s (1.49×) | — | 0.044 s (1.39×) |
| bitset | 0.024 s | 0.025 s (1.06×) | 0.025 s (1.06×) | — | 0.018 s (0.75×) |
| blackscholes | 0.937 s | 0.609 s (0.65×) | 0.991 s (1.06×) | — | 0.405 s (0.43×) |
| bloom | 0.042 s | 0.042 s (1.01×) | 0.065 s (1.56×) | — | 0.064 s (1.53×) |
| brainf | 0.027 s | 0.025 s (0.91×) | 0.022 s (0.82×) | — | 0.020 s (0.76×) |
| bsearch | 0.722 s | 0.602 s (0.83×) | 0.493 s (0.68×) | — | 0.264 s (0.37×) |
| bwt | 0.193 s | 0.072 s (0.38×) | 0.110 s (0.57×) | — | 0.046 s (0.24×) |
| catalan | 0.096 s | 0.254 s (2.66×) | 0.081 s (0.85×) | — | 0.103 s (1.08×) |
| chacha20 | 0.021 s | 0.024 s (1.16×) | 0.046 s (2.24×) | — | 0.027 s (1.30×) |
| coins | 0.135 s | 0.135 s (1.00×) | 0.149 s (1.11×) | — | 0.149 s (1.11×) |
| collatz | 0.393 s | 0.389 s (0.99×) | 0.337 s (0.86×) | — | 0.125 s (0.32×) |
| components | 0.019 s | 0.034 s (1.79×) | 0.021 s (1.09×) | — | 0.020 s (1.05×) |
| coprime | 0.373 s | 0.375 s (1.01×) | 0.366 s (0.98×) | — | 0.134 s (0.36×) |
| crc32 | 0.025 s | 0.025 s (1.01×) | 0.025 s (1.00×) | — | 0.026 s (1.03×) |
| crc64 | 0.025 s | 0.025 s (1.00×) | 0.025 s (1.01×) | — | 0.026 s (1.03×) |
| csv | 0.083 s | 0.057 s (0.69×) | 0.190 s (2.29×) | — | 0.102 s (1.23×) |
| dct | 0.133 s | 0.165 s (1.24×) | 0.358 s (2.68×) | — | 0.172 s (1.29×) |
| deflate | 0.231 s | 0.296 s (1.28×) | 0.266 s (1.15×) | — | 0.252 s (1.09×) |
| diff | 0.045 s | 0.098 s (2.18×) | 0.069 s (1.54×) | — | 0.034 s (0.75×) |
| dither | 0.155 s | 0.101 s (0.65×) | 0.208 s (1.34×) | — | 0.072 s (0.46×) |
| expr | 0.149 s | 0.110 s (0.74×) | 0.156 s (1.05×) | — | 0.075 s (0.50×) |
| fenwick | 0.086 s | 0.085 s (0.98×) | 0.092 s (1.07×) | — | 0.069 s (0.80×) |
| fft | 0.194 s | 0.192 s (0.99×) | 0.121 s (0.62×) | — | 0.105 s (0.54×) |
| fft_map | 0.196 s | 0.192 s (0.98×) | 0.607 s (3.10×) | — | 0.329 s (1.68×) |
| fib | 0.109 s | 0.096 s (0.88×) | 0.092 s (0.84×) | 0.040 s (0.37×) | 0.042 s (0.38×) |
| fibmod | 0.299 s | 0.302 s (1.01×) | 0.235 s (0.79×) | — | 0.069 s (0.23×) |
| filters | 0.189 s | 0.134 s (0.71×) | 0.135 s (0.71×) | 0.133 s (0.70×) | 0.063 s (0.33×) |
| filters_stencil | 0.189 s | 0.134 s (0.71×) | 0.143 s (0.76×) | — | 0.060 s (0.32×) |
| flood | 0.089 s | 0.119 s (1.34×) | 0.099 s (1.11×) | — | 0.099 s (1.12×) |
| floyd | 0.223 s | 0.061 s (0.27×) | 0.115 s (0.52×) | — | 0.083 s (0.37×) |
| fnv1a | 0.015 s | 0.016 s (1.03×) | 0.016 s (1.02×) | — | 0.016 s (1.06×) |
| gauss | 0.130 s | 0.132 s (1.02×) | 0.084 s (0.65×) | — | 0.071 s (0.55×) |
| gridcheck | 0.235 s | 0.237 s (1.01×) | 0.138 s (0.59×) | — | 0.137 s (0.58×) |
| hashmap | 0.084 s | 0.087 s (1.04×) | 0.091 s (1.09×) | — | 0.070 s (0.83×) |
| headers | 0.066 s | 0.073 s (1.12×) | 0.103 s (1.56×) | — | 0.076 s (1.15×) |
| heap | 0.114 s | 0.120 s (1.06×) | 0.106 s (0.94×) | — | 0.108 s (0.95×) |
| heat | 0.145 s | 0.445 s (3.07×) | 0.823 s (5.67×) | — | 0.434 s (2.99×) |
| histeq | 0.070 s | 0.063 s (0.89×) | 0.101 s (1.45×) | — | 0.054 s (0.78×) |
| http | — | 0.683 s | 0.810 s | — | 0.548 s |
| http_echo | — | 1.013 s | 1.047 s | — | 0.794 s |
| http_parse | 0.158 s | 0.057 s (0.36×) | 0.163 s (1.03×) | — | 0.133 s (0.85×) |
| http_route | — | 0.890 s | 1.039 s | — | 0.758 s |
| huffman | 0.007 s | 0.008 s (1.06×) | 0.011 s (1.58×) | — | 0.015 s (2.02×) |
| hull | 0.320 s | 0.106 s (0.33×) | 0.123 s (0.38×) | — | 0.111 s (0.35×) |
| ini | 0.101 s | 0.113 s (1.13×) | 0.242 s (2.40×) | — | 0.156 s (1.54×) |
| integral | 0.172 s | 0.170 s (0.99×) | 0.504 s (2.93×) | — | 0.224 s (1.30×) |
| intervals | 0.259 s | 0.087 s (0.34×) | 0.051 s (0.20×) | — | 0.041 s (0.16×) |
| ising | 0.172 s | 0.158 s (0.92×) | 0.131 s (0.76×) | — | 0.076 s (0.44×) |
| json | 0.473 s | 0.330 s (0.70×) | 0.192 s (0.41×) | — | 0.176 s (0.37×) |
| kmeans | 0.658 s | 0.668 s (1.01×) | 0.380 s (0.58×) | — | 0.208 s (0.32×) |
| kmp | 0.090 s | 0.063 s (0.70×) | 0.081 s (0.90×) | — | 0.111 s (1.23×) |
| knapsack | 0.109 s | 0.115 s (1.06×) | 0.077 s (0.71×) | — | 0.100 s (0.91×) |
| knight | 0.371 s | 0.570 s (1.53×) | 0.724 s (1.95×) | — | 0.322 s (0.87×) |
| langton | 0.179 s | 0.170 s (0.95×) | 0.167 s (0.93×) | — | 0.168 s (0.94×) |
| lcs | 0.247 s | 0.238 s (0.96×) | 0.322 s (1.30×) | — | 0.324 s (1.31×) |
| levenshtein | 0.117 s | 0.066 s (0.57×) | 0.093 s (0.79×) | — | 0.047 s (0.40×) |
| life | 0.568 s | 0.805 s (1.42×) | 1.610 s (2.84×) | — | 0.628 s (1.11×) |
| lis | 0.210 s | 0.189 s (0.90×) | 0.102 s (0.49×) | — | 0.102 s (0.49×) |
| lisp | 0.153 s | 0.130 s (0.85×) | 0.231 s (1.52×) | — | 0.122 s (0.80×) |
| lru | 0.032 s | 0.033 s (1.04×) | 0.039 s (1.23×) | — | 0.040 s (1.25×) |
| lu | 0.064 s | 0.063 s (0.99×) | 0.050 s (0.79×) | — | 0.042 s (0.65×) |
| lz77 | 0.006 s | 0.008 s (1.30×) | 0.011 s (1.90×) | — | 0.011 s (1.93×) |
| lzw | 0.045 s | 0.046 s (1.02×) | 0.053 s (1.18×) | — | 0.049 s (1.07×) |
| manacher | 0.038 s | 0.039 s (1.02×) | 0.038 s (0.99×) | — | 0.039 s (1.01×) |
| mandelbrot | 0.495 s | 0.576 s (1.16×) | 0.144 s (0.29×) | 0.159 s (0.32×) | 0.057 s (0.12×) |
| mapcount | 0.047 s | 0.069 s (1.46×) | 0.079 s (1.67×) | — | 0.068 s (1.45×) |
| markdown | 0.154 s | 0.252 s (1.64×) | 0.392 s (2.54×) | — | 0.194 s (1.26×) |
| matchain | 0.027 s | 0.030 s (1.08×) | 0.030 s (1.09×) | — | 0.028 s (1.04×) |
| matmul | 0.109 s | 0.108 s (0.99×) | 0.059 s (0.54×) | 0.344 s (3.16×) | 0.039 s (0.36×) |
| maze | 0.019 s | 0.027 s (1.45×) | 0.018 s (0.97×) | — | 0.019 s (1.01×) |
| md5 | 0.025 s | 0.030 s (1.18×) | 0.027 s (1.05×) | — | 0.025 s (1.00×) |
| millerrabin | 0.515 s | 0.591 s (1.15×) | 0.898 s (1.75×) | — | 0.257 s (0.50×) |
| montecarlo | 0.129 s | 0.130 s (1.01×) | 0.129 s (1.00×) | — | 0.063 s (0.49×) |
| mst | 0.160 s | 0.058 s (0.36×) | 0.059 s (0.37×) | — | 0.054 s (0.34×) |
| murmur3 | 0.009 s | 0.009 s (1.06×) | 0.010 s (1.08×) | — | 0.010 s (1.14×) |
| nbody | 0.093 s | 0.099 s (1.06×) | 0.056 s (0.60×) | — | 0.056 s (0.60×) |
| nqueens | 0.974 s | 0.977 s (1.00×) | 1.031 s (1.06×) | — | 0.398 s (0.41×) |
| numparse | 0.209 s | 0.289 s (1.38×) | 0.248 s (1.19×) | — | 0.196 s (0.94×) |
| pagerank | 0.100 s | 0.047 s (0.47×) | 0.077 s (0.77×) | — | 0.039 s (0.39×) |
| partitions | 0.098 s | 0.091 s (0.93×) | 0.093 s (0.95×) | — | 0.094 s (0.96×) |
| paths | 0.052 s | 0.057 s (1.08×) | 0.057 s (1.09×) | 0.037 s (0.71×) | 0.057 s (1.08×) |
| pip | 0.324 s | 0.543 s (1.68×) | 0.474 s (1.46×) | — | 0.224 s (0.69×) |
| polyeval | 0.127 s | 0.126 s (0.99×) | 0.127 s (1.00×) | — | 0.056 s (0.44×) |
| prefix_sum | 0.208 s | 0.414 s (1.99×) | 0.206 s (0.99×) | 0.147 s (0.71×) | 0.151 s (0.72×) |
| qoi | 0.024 s | 0.034 s (1.38×) | 0.039 s (1.58×) | 0.024 s (0.97×) | 0.026 s (1.07×) |
| radix | 0.092 s | 0.095 s (1.03×) | 0.160 s (1.73×) | — | 0.152 s (1.64×) |
| randwalk | 0.112 s | 0.112 s (1.00×) | 0.154 s (1.38×) | — | 0.074 s (0.66×) |
| rangemin | 0.292 s | 0.308 s (1.06×) | 0.350 s (1.20×) | — | 0.151 s (0.52×) |
| records | 0.019 s | 0.100 s (5.24×) | 0.019 s (0.98×) | 0.056 s (2.93×) | 0.012 s (0.65×) |
| regex | 0.048 s | 0.056 s (1.17×) | 0.051 s (1.06×) | — | 0.029 s (0.60×) |
| rle | 0.019 s | 0.022 s (1.17×) | 0.044 s (2.27×) | — | 0.044 s (2.29×) |
| roman | 0.059 s | 0.171 s (2.91×) | 0.164 s (2.78×) | — | 0.071 s (1.21×) |
| rotate | 0.189 s | 0.268 s (1.42×) | 0.251 s (1.33×) | — | 0.159 s (0.84×) |
| rule110 | 0.284 s | 0.444 s (1.56×) | 1.682 s (5.92×) | — | 0.897 s (3.16×) |
| sandpile | 0.194 s | 0.756 s (3.89×) | 0.571 s (2.94×) | — | 0.572 s (2.94×) |
| scale | 0.438 s | 0.415 s (0.95×) | 0.231 s (0.53×) | 0.308 s (0.70×) | 0.105 s (0.24×) |
| segments | 0.083 s | 0.097 s (1.17×) | 0.121 s (1.45×) | — | 0.063 s (0.75×) |
| select | 0.658 s | 0.942 s (1.43×) | 0.680 s (1.03×) | — | 0.345 s (0.52×) |
| semver | 0.298 s | 0.338 s (1.13×) | 0.426 s (1.43×) | — | 0.221 s (0.74×) |
| sha1 | 0.013 s | 0.015 s (1.15×) | 0.021 s (1.60×) | — | 0.021 s (1.55×) |
| sha256 | 0.011 s | 0.013 s (1.13×) | 0.016 s (1.45×) | — | 0.017 s (1.47×) |
| shuffle | 0.126 s | 0.126 s (1.00×) | 0.125 s (0.99×) | — | 0.128 s (1.01×) |
| sieve | 0.147 s | 0.198 s (1.35×) | 0.380 s (2.58×) | — | 0.185 s (1.26×) |
| siphash | 0.037 s | 0.036 s (0.98×) | 0.015 s (0.41×) | — | 0.011 s (0.28×) |
| sort | 1.304 s | 0.182 s (0.14×) | 0.135 s (0.10×) | 0.113 s (0.09×) | 0.094 s (0.07×) |
| soundex | 0.198 s | 0.240 s (1.21×) | 0.195 s (0.98×) | — | 0.103 s (0.52×) |
| sudoku | 0.208 s | 0.248 s (1.19×) | 0.430 s (2.07×) | — | 0.285 s (1.37×) |
| sum_of_squares | 0.018 s | 0.041 s (2.31×) | 0.014 s (0.81×) | 0.025 s (1.42×) | 0.009 s (0.52×) |
| template | 0.097 s | 0.198 s (2.03×) | 0.219 s (2.25×) | — | 0.135 s (1.39×) |
| tokenize | 0.063 s | 0.035 s (0.56×) | 0.042 s (0.66×) | — | 0.022 s (0.36×) |
| topo | 0.026 s | 0.040 s (1.52×) | 0.053 s (2.01×) | — | 0.038 s (1.46×) |
| totient | 0.163 s | 0.164 s (1.00×) | 0.183 s (1.12×) | — | 0.184 s (1.13×) |
| traffic | 0.133 s | 0.759 s (5.72×) | 0.329 s (2.48×) | — | 0.205 s (1.55×) |
| translit | 0.020 s | 0.028 s (1.40×) | 0.051 s (2.55×) | — | 0.049 s (2.46×) |
| tree | 0.929 s | 1.065 s (1.15×) | 0.259 s (0.28×) | 0.649 s (0.70×) | 0.145 s (0.16×) |
| trie | 0.028 s | 0.049 s (1.77×) | 0.059 s (2.10×) | — | 0.046 s (1.63×) |
| tsp | 0.165 s | 0.238 s (1.45×) | 0.415 s (2.52×) | — | 0.184 s (1.12×) |
| ui | — | — | 0.035 s | — | 0.033 s |
| url | 0.179 s | 0.095 s (0.53×) | 0.236 s (1.32×) | — | 0.110 s (0.61×) |
| utf8 | 0.054 s | 0.064 s (1.17×) | 0.073 s (1.35×) | — | 0.026 s (0.48×) |
| varint | 0.044 s | 0.054 s (1.23×) | 0.069 s (1.58×) | — | 0.063 s (1.43×) |
| vm | 0.017 s | 0.020 s (1.17×) | 0.014 s (0.83×) | — | 0.014 s (0.82×) |
| wordfreq | 0.098 s | 0.051 s (0.52×) | 0.135 s (1.37×) | — | 0.126 s (1.28×) |
| wordwrap | 0.052 s | 0.200 s (3.86×) | 0.178 s (3.43×) | — | 0.141 s (2.73×) |
| xmltags | 0.070 s | 0.053 s (0.76×) | 0.207 s (2.96×) | — | 0.132 s (1.88×) |
| xxhash32 | 0.008 s | 0.007 s (0.98×) | 0.008 s (1.00×) | — | 0.008 s (1.09×) |
| xxhash64 | 0.007 s | 0.008 s (1.16×) | 0.009 s (1.37×) | — | 0.009 s (1.37×) |
| zalgo | 0.021 s | 0.026 s (1.25×) | 0.028 s (1.36×) | — | 0.027 s (1.30×) |

How this was measured: 2026-12-31 23:32 UTC, a GitHub-hosted runner (shared), AMD64 Family 25 Model 17 Stepping 1, AuthenticAMD, 4 cores, 0.0 GB of memory, Windows 2025Server (10.0.26100); commit 5cc1e455c702, mimic 0.4.9 (5cc1e455c, LLVM 23.1.4); C: clang version 23.1.4, -O3 -march=native; Rust: rustc 1.101.0 (4fe83d837 2026-12-22), -C opt-level=3 -C target-cpu=native; best of 5 runs after a warm-up; Python 3.12.10 for the runner.

### The whole corpus on CI machines (0.4.8, 2026-12-29)

All benchmarks of the corpus on GitHub's CI machines, run [52614987468](https://github.com/mimiccodes/mimic/actions/runs/52614987468): best of 5 runs after a warm-up; each ratio is to C (below 1.0 is faster than C). C and Rust run their sequential versions on one core; Rust + Rayon is the parallel Rust version, where there is one.

Against 0.4.7 (the same kind of machines, [phase pages](https://github.com/mimiccodes/mimic/tree/bench/phases/0.4.7)), Mimic's ratio to C, geometric mean over every benchmark measured in both:

| System | 0.4.7, 1 core | 0.4.8, 1 core | 0.4.7, all cores | 0.4.8, all cores |
|---|---|---|---|---|
| Linux x86-64 | 1.20× | 1.10× | 0.79× | 0.74× |
| macOS arm64 | 1.30× | 1.22× | 0.84× | 0.83× |
| Windows x86-64 | 1.27× | 1.19× | 0.90× | 0.82× |

Mimic is closer to C on all three systems. 15 benchmarks are faster by more than 10% (Mimic's ratio to C on one core) on all three: `adler32`, `backprop`, `base64`, `crc32`, `dither`, `fnv1a`, `headers`, `murmur3`, `qoi`, `records`, `sha1`, `sha256`, `shuffle`, `sudoku`, `varint`. None is slower by more than 10% on all three. The Linux machine of this run is an AMD EPYC 9V45 (Zen 5), where 0.4.7's was an EPYC 7763 (Zen 3), so the Linux comparison is across two kinds of processor. No benchmark is new in 0.4.8.

The held-out set on 0.4.8, on a dedicated AWS machine (run [52494352410](https://github.com/mimiccodes/mimic/actions/runs/52494352410)): Mimic on one core against C, geometric mean 1.22×. The slowest: `polynomial` 2.24×. The stage's goal (at most 1.5×, no program above 3×) is met.

**Linux x86-64** (AMD EPYC 9V45 96-Core Processor, Linux 7.0.0-1020-azure, 4 cores, load average 1.4 at the end)

| Benchmark | C | Rust | Mimic, 1 core | Rust + Rayon, all cores | Mimic, all cores |
|---|---|---|---|---|---|
| adler32 | 0.021 s | 0.021 s (1.00×) | 0.025 s (1.24×) | — | 0.026 s (1.25×) |
| aho | 0.015 s | 0.015 s (1.03×) | 0.042 s (2.80×) | — | 0.046 s (3.09×) |
| anagram | 0.048 s | 0.040 s (0.83×) | 0.047 s (0.98×) | — | 0.036 s (0.76×) |
| backprop | 0.119 s | — | 0.090 s (0.75×) | — | 0.059 s (0.50×) |
| base32 | 0.008 s | 0.015 s (1.74×) | 0.015 s (1.75×) | — | 0.008 s (0.96×) |
| base64 | 0.013 s | 0.013 s (0.97×) | 0.025 s (1.95×) | — | 0.015 s (1.14×) |
| bellman | 0.011 s | 0.013 s (1.20×) | 0.048 s (4.37×) | — | 0.024 s (2.15×) |
| bfs | 0.015 s | 0.022 s (1.49×) | 0.031 s (2.08×) | — | 0.021 s (1.43×) |
| bigfact | 0.129 s | 0.131 s (1.02×) | 0.128 s (0.99×) | — | 0.132 s (1.02×) |
| bigmul | 0.076 s | 0.073 s (0.96×) | 0.074 s (0.97×) | — | 0.050 s (0.66×) |
| bipartite | 0.012 s | 0.023 s (1.86×) | 0.026 s (2.09×) | — | 0.017 s (1.37×) |
| bitpack | 0.039 s | 0.036 s (0.93×) | 0.024 s (0.62×) | — | 0.015 s (0.40×) |
| bitset | 0.016 s | 0.015 s (0.97×) | 0.012 s (0.76×) | — | 0.007 s (0.46×) |
| blackscholes | 0.815 s | 0.386 s (0.47×) | 0.811 s (1.00×) | — | 0.285 s (0.35×) |
| bloom | 0.026 s | 0.026 s (0.99×) | 0.028 s (1.07×) | — | 0.025 s (0.94×) |
| brainf | 0.014 s | 0.015 s (1.06×) | 0.012 s (0.84×) | — | 0.012 s (0.84×) |
| bsearch | 0.604 s | 0.493 s (0.82×) | 0.259 s (0.43×) | — | 0.118 s (0.20×) |
| bwt | 0.110 s | 0.033 s (0.30×) | 0.084 s (0.77×) | — | 0.031 s (0.29×) |
| catalan | 0.041 s | 0.161 s (3.97×) | 0.034 s (0.84×) | — | 0.055 s (1.36×) |
| chacha20 | 0.018 s | 0.020 s (1.13×) | 0.038 s (2.10×) | — | 0.015 s (0.83×) |
| coins | 0.099 s | 0.099 s (1.00×) | 0.096 s (0.97×) | — | 0.096 s (0.97×) |
| collatz | 0.304 s | 0.303 s (1.00×) | 0.354 s (1.16×) | — | 0.092 s (0.30×) |
| components | 0.013 s | 0.022 s (1.72×) | 0.015 s (1.13×) | — | 0.013 s (1.02×) |
| coprime | 0.351 s | 0.340 s (0.97×) | 0.348 s (0.99×) | — | 0.116 s (0.33×) |
| crc32 | 0.019 s | 0.019 s (1.01×) | 0.016 s (0.86×) | — | 0.017 s (0.91×) |
| crc64 | 0.019 s | 0.019 s (1.00×) | 0.017 s (0.89×) | — | 0.017 s (0.89×) |
| csv | 0.043 s | 0.033 s (0.77×) | 0.077 s (1.80×) | — | 0.049 s (1.14×) |
| dct | 0.104 s | 0.100 s (0.96×) | 0.193 s (1.85×) | — | 0.100 s (0.96×) |
| deflate | 0.168 s | 0.217 s (1.30×) | 0.186 s (1.11×) | — | 0.178 s (1.06×) |
| diff | 0.031 s | 0.035 s (1.14×) | 0.052 s (1.67×) | — | 0.023 s (0.74×) |
| dither | 0.096 s | 0.079 s (0.82×) | 0.111 s (1.15×) | — | 0.044 s (0.46×) |
| expr | 0.087 s | 0.052 s (0.60×) | 0.098 s (1.13×) | — | 0.045 s (0.52×) |
| fenwick | 0.103 s | 0.108 s (1.05×) | 0.099 s (0.96×) | — | 0.078 s (0.75×) |
| fft | 0.154 s | 0.158 s (1.02×) | 0.074 s (0.48×) | — | 0.080 s (0.52×) |
| fft_map | 0.158 s | 0.159 s (1.01×) | 0.563 s (3.57×) | — | 0.234 s (1.48×) |
| fib | 0.077 s | 0.073 s (0.95×) | 0.074 s (0.96×) | 0.029 s (0.38×) | 0.030 s (0.39×) |
| fibmod | 0.232 s | 0.232 s (1.00×) | 0.184 s (0.79×) | — | 0.051 s (0.22×) |
| filters | 0.120 s | 0.096 s (0.80×) | 0.109 s (0.91×) | 0.093 s (0.77×) | 0.047 s (0.40×) |
| filters_stencil | 0.121 s | 0.098 s (0.81×) | 0.094 s (0.78×) | — | 0.041 s (0.34×) |
| flood | 0.085 s | 0.082 s (0.97×) | 0.083 s (0.99×) | — | 0.082 s (0.97×) |
| floyd | 0.156 s | 0.050 s (0.32×) | 0.078 s (0.50×) | — | 0.057 s (0.36×) |
| fnv1a | 0.011 s | 0.011 s (1.01×) | 0.009 s (0.77×) | — | 0.009 s (0.79×) |
| gauss | 0.063 s | 0.069 s (1.10×) | 0.050 s (0.79×) | — | 0.040 s (0.64×) |
| gridcheck | 0.159 s | 0.163 s (1.02×) | 0.107 s (0.67×) | — | 0.106 s (0.66×) |
| hashmap | 0.065 s | 0.067 s (1.03×) | 0.066 s (1.02×) | — | 0.046 s (0.72×) |
| headers | 0.053 s | 0.061 s (1.14×) | 0.065 s (1.22×) | — | 0.043 s (0.81×) |
| heap | 0.094 s | 0.104 s (1.11×) | 0.076 s (0.81×) | — | 0.077 s (0.82×) |
| heat | 0.107 s | 0.338 s (3.16×) | 0.574 s (5.36×) | — | 0.302 s (2.82×) |
| histeq | 0.038 s | 0.033 s (0.88×) | 0.047 s (1.25×) | — | 0.036 s (0.97×) |
| http | 0.223 s | 0.371 s (1.66×) | 0.270 s (1.21×) | — | 0.239 s (1.07×) |
| http_echo | 0.308 s | 0.562 s (1.82×) | 0.365 s (1.18×) | — | 0.339 s (1.10×) |
| http_parse | 0.042 s | 0.039 s (0.93×) | 0.075 s (1.80×) | — | 0.066 s (1.59×) |
| http_route | 0.316 s | 0.454 s (1.44×) | 0.365 s (1.15×) | — | 0.321 s (1.02×) |
| huffman | 0.003 s | 0.003 s (1.05×) | 0.007 s (2.28×) | — | 0.009 s (3.09×) |
| hull | 0.326 s | 0.084 s (0.26×) | 0.088 s (0.27×) | — | 0.074 s (0.23×) |
| ini | 0.039 s | 0.057 s (1.44×) | 0.128 s (3.27×) | — | 0.081 s (2.06×) |
| integral | 0.109 s | 0.111 s (1.01×) | 0.283 s (2.59×) | — | 0.101 s (0.93×) |
| intervals | 0.212 s | 0.070 s (0.33×) | 0.030 s (0.14×) | — | 0.020 s (0.09×) |
| ising | 0.120 s | 0.109 s (0.91×) | 0.084 s (0.70×) | — | 0.047 s (0.40×) |
| json | 0.183 s | 0.165 s (0.90×) | 0.112 s (0.61×) | — | 0.107 s (0.58×) |
| kmeans | 0.540 s | 0.576 s (1.07×) | 0.472 s (0.88×) | — | 0.242 s (0.45×) |
| kmp | 0.068 s | 0.030 s (0.45×) | 0.057 s (0.84×) | — | 0.055 s (0.81×) |
| knapsack | 0.079 s | 0.079 s (1.00×) | 0.033 s (0.42×) | — | 0.043 s (0.55×) |
| knight | 0.301 s | 0.419 s (1.40×) | 0.545 s (1.81×) | — | 0.236 s (0.78×) |
| langton | 0.179 s | 0.171 s (0.96×) | 0.142 s (0.80×) | — | 0.142 s (0.80×) |
| lcs | 0.210 s | 0.212 s (1.01×) | 0.278 s (1.32×) | — | 0.283 s (1.35×) |
| levenshtein | 0.102 s | 0.046 s (0.44×) | 0.085 s (0.83×) | — | 0.033 s (0.33×) |
| life | 0.434 s | 0.615 s (1.42×) | 1.375 s (3.17×) | — | 0.533 s (1.23×) |
| lis | 0.204 s | 0.187 s (0.92×) | 0.088 s (0.43×) | — | 0.088 s (0.43×) |
| lisp | 0.107 s | 0.089 s (0.83×) | 0.111 s (1.04×) | — | 0.064 s (0.60×) |
| lru | 0.020 s | 0.021 s (1.04×) | 0.024 s (1.20×) | — | 0.024 s (1.19×) |
| lu | 0.041 s | 0.040 s (0.98×) | 0.030 s (0.74×) | — | 0.027 s (0.65×) |
| lz77 | 0.002 s | 0.002 s (1.06×) | 0.006 s (3.46×) | — | 0.006 s (3.41×) |
| lzw | 0.036 s | 0.036 s (0.98×) | 0.037 s (1.01×) | — | 0.034 s (0.92×) |
| manacher | 0.034 s | 0.036 s (1.06×) | 0.023 s (0.67×) | — | 0.022 s (0.65×) |
| mandelbrot | 0.425 s | 0.423 s (0.99×) | 0.130 s (0.30×) | 0.124 s (0.29×) | 0.039 s (0.09×) |
| mapcount | 0.034 s | 0.048 s (1.42×) | 0.050 s (1.46×) | — | 0.043 s (1.27×) |
| markdown | 0.078 s | 0.122 s (1.58×) | 0.252 s (3.25×) | — | 0.128 s (1.65×) |
| matchain | 0.014 s | 0.016 s (1.12×) | 0.040 s (2.82×) | — | 0.030 s (2.09×) |
| matmul | 0.103 s | 0.096 s (0.94×) | 0.036 s (0.35×) | 0.235 s (2.28×) | 0.019 s (0.18×) |
| maze | 0.011 s | 0.014 s (1.27×) | 0.013 s (1.24×) | — | 0.013 s (1.17×) |
| md5 | 0.019 s | 0.018 s (0.95×) | 0.016 s (0.84×) | — | 0.015 s (0.79×) |
| millerrabin | 0.440 s | 0.495 s (1.12×) | 0.748 s (1.70×) | — | 0.211 s (0.48×) |
| montecarlo | 0.055 s | 0.055 s (1.00×) | 0.055 s (1.00×) | — | 0.025 s (0.46×) |
| mst | 0.127 s | 0.044 s (0.34×) | 0.044 s (0.35×) | — | 0.037 s (0.29×) |
| murmur3 | 0.006 s | 0.006 s (1.04×) | 0.003 s (0.60×) | — | 0.004 s (0.63×) |
| nbody | 0.060 s | 0.069 s (1.15×) | 0.036 s (0.59×) | — | 0.036 s (0.59×) |
| nqueens | 0.923 s | 0.932 s (1.01×) | 0.916 s (0.99×) | — | 0.287 s (0.31×) |
| numparse | 0.131 s | 0.209 s (1.60×) | 0.155 s (1.19×) | — | 0.117 s (0.89×) |
| pagerank | 0.076 s | 0.035 s (0.46×) | 0.081 s (1.07×) | — | 0.032 s (0.42×) |
| partitions | 0.057 s | 0.055 s (0.97×) | 0.056 s (1.00×) | — | 0.055 s (0.97×) |
| paths | 0.039 s | 0.045 s (1.16×) | 0.039 s (1.00×) | 0.026 s (0.67×) | 0.039 s (1.00×) |
| pip | 0.259 s | 0.361 s (1.39×) | 0.304 s (1.17×) | — | 0.150 s (0.58×) |
| polyeval | 0.100 s | 0.103 s (1.03×) | 0.100 s (1.00×) | — | 0.032 s (0.32×) |
| prefix_sum | 0.327 s | 0.358 s (1.09×) | 0.075 s (0.23×) | 0.183 s (0.56×) | 0.054 s (0.17×) |
| qoi | 0.015 s | 0.020 s (1.34×) | 0.028 s (1.86×) | 0.016 s (1.10×) | 0.020 s (1.33×) |
| radix | 0.087 s | 0.086 s (0.99×) | 0.081 s (0.94×) | — | 0.069 s (0.80×) |
| randwalk | 0.055 s | 0.056 s (1.02×) | 0.080 s (1.45×) | — | 0.036 s (0.65×) |
| rangemin | 0.236 s | 0.238 s (1.01×) | 0.229 s (0.97×) | — | 0.086 s (0.36×) |
| records | 0.019 s | 0.075 s (4.03×) | 0.006 s (0.31×) | 0.045 s (2.44×) | 0.004 s (0.23×) |
| regex | 0.032 s | 0.036 s (1.12×) | 0.042 s (1.29×) | — | 0.021 s (0.65×) |
| rle | 0.013 s | 0.012 s (0.97×) | 0.024 s (1.91×) | — | 0.024 s (1.84×) |
| roman | 0.050 s | 0.113 s (2.25×) | 0.118 s (2.36×) | — | 0.048 s (0.96×) |
| rotate | 0.118 s | 0.156 s (1.31×) | 0.153 s (1.29×) | — | 0.075 s (0.63×) |
| rule110 | 0.226 s | 0.305 s (1.35×) | 1.356 s (6.01×) | — | 0.705 s (3.12×) |
| sandpile | 0.090 s | 0.535 s (5.96×) | 0.392 s (4.37×) | — | 0.392 s (4.36×) |
| scale | 0.095 s | 0.333 s (3.52×) | 0.127 s (1.34×) | 0.234 s (2.46×) | 0.058 s (0.62×) |
| segments | 0.051 s | 0.055 s (1.08×) | 0.071 s (1.39×) | — | 0.034 s (0.68×) |
| select | 0.675 s | 0.957 s (1.42×) | 0.401 s (0.59×) | — | 0.200 s (0.30×) |
| semver | 0.202 s | 0.197 s (0.98×) | 0.233 s (1.15×) | — | 0.123 s (0.61×) |
| sha1 | 0.008 s | 0.009 s (1.09×) | 0.013 s (1.59×) | — | 0.014 s (1.64×) |
| sha256 | 0.007 s | 0.007 s (1.04×) | 0.009 s (1.39×) | — | 0.009 s (1.41×) |
| shuffle | 0.129 s | 0.129 s (1.00×) | 0.099 s (0.77×) | — | 0.098 s (0.76×) |
| sieve | 0.102 s | 0.112 s (1.10×) | 0.213 s (2.10×) | — | 0.105 s (1.03×) |
| siphash | 0.023 s | 0.023 s (1.00×) | 0.007 s (0.28×) | — | 0.004 s (0.16×) |
| sort | 0.420 s | 0.142 s (0.34×) | 0.084 s (0.20×) | 0.090 s (0.21×) | 0.060 s (0.14×) |
| soundex | 0.166 s | 0.110 s (0.66×) | 0.150 s (0.91×) | — | 0.070 s (0.42×) |
| sudoku | 0.195 s | 0.227 s (1.16×) | 0.315 s (1.61×) | — | 0.206 s (1.05×) |
| sum_of_squares | 0.009 s | 0.016 s (1.77×) | 0.004 s (0.51×) | 0.009 s (1.04×) | 0.003 s (0.31×) |
| template | 0.055 s | 0.078 s (1.43×) | 0.133 s (2.44×) | — | 0.092 s (1.67×) |
| tokenize | 0.020 s | 0.018 s (0.92×) | 0.022 s (1.10×) | — | 0.012 s (0.59×) |
| topo | 0.019 s | 0.021 s (1.13×) | 0.039 s (2.06×) | — | 0.024 s (1.26×) |
| totient | 0.186 s | 0.188 s (1.01×) | 0.176 s (0.94×) | — | 0.172 s (0.93×) |
| traffic | 0.062 s | 0.603 s (9.71×) | 0.238 s (3.83×) | — | 0.136 s (2.20×) |
| translit | 0.014 s | 0.020 s (1.37×) | 0.030 s (2.09×) | — | 0.030 s (2.09×) |
| tree | 0.296 s | 0.377 s (1.28×) | 0.124 s (0.42×) | 0.318 s (1.08×) | 0.056 s (0.19×) |
| trie | 0.030 s | 0.019 s (0.65×) | 0.031 s (1.03×) | — | 0.024 s (0.80×) |
| tsp | 0.183 s | 0.230 s (1.26×) | 0.424 s (2.32×) | — | 0.176 s (0.96×) |
| ui | — | — | 0.023 s | — | 0.020 s |
| url | 0.051 s | 0.054 s (1.07×) | 0.134 s (2.62×) | — | 0.061 s (1.20×) |
| utf8 | 0.044 s | 0.051 s (1.17×) | 0.055 s (1.25×) | — | 0.019 s (0.43×) |
| varint | 0.045 s | 0.051 s (1.13×) | 0.054 s (1.19×) | — | 0.051 s (1.12×) |
| vm | 0.008 s | 0.009 s (1.16×) | 0.014 s (1.75×) | — | 0.014 s (1.74×) |
| wordfreq | 0.104 s | 0.039 s (0.38×) | 0.098 s (0.94×) | — | 0.079 s (0.76×) |
| wordwrap | 0.031 s | 0.137 s (4.36×) | 0.099 s (3.15×) | — | 0.093 s (2.96×) |
| xmltags | 0.036 s | 0.034 s (0.93×) | 0.117 s (3.21×) | — | 0.079 s (2.17×) |
| xxhash32 | 0.004 s | 0.005 s (1.04×) | 0.003 s (0.59×) | — | 0.003 s (0.61×) |
| xxhash64 | 0.004 s | 0.005 s (1.09×) | 0.003 s (0.61×) | — | 0.003 s (0.65×) |
| zalgo | 0.023 s | 0.027 s (1.16×) | 0.015 s (0.67×) | — | 0.014 s (0.62×) |

How this was measured: 2026-12-29 21:27 UTC, a GitHub-hosted runner (shared), AMD EPYC 9V45 96-Core Processor, 4 cores, 15.6 GB of memory, Linux 7.0.0-1020-azure (#21~24.04.2-Ubuntu SMP PREEMPT Tue Nov 10 01:36:36 UTC 2026); commit 69bd10e8fa88, mimic 0.4.8 (69bd10e8f, LLVM 23.1.4); C: clang version 23.1.4, -O3 -march=native; Rust: rustc 1.101.0 (4fe83d837 2026-12-22), -C opt-level=3 -C target-cpu=native; best of 5 runs after a warm-up; Python 3.12.3 for the runner.

**macOS arm64** (Apple M1 (Virtual), Darwin 24.6.0, 3 cores, load average 1.8 at the end)

| Benchmark | C | Rust | Mimic, 1 core | Rust + Rayon, all cores | Mimic, all cores |
|---|---|---|---|---|---|
| adler32 | 0.032 s | 0.031 s (0.98×) | 0.042 s (1.33×) | — | 0.040 s (1.25×) |
| aho | 0.021 s | 0.020 s (0.97×) | 0.069 s (3.39×) | — | 0.071 s (3.45×) |
| anagram | 0.038 s | 0.039 s (1.03×) | 0.054 s (1.41×) | — | 0.055 s (1.44×) |
| backprop | 0.427 s | — | 0.224 s (0.52×) | — | 0.267 s (0.63×) |
| base32 | 0.016 s | 0.025 s (1.60×) | 0.023 s (1.46×) | — | 0.016 s (1.04×) |
| base64 | 0.013 s | 0.014 s (1.02×) | 0.036 s (2.68×) | — | 0.025 s (1.90×) |
| bellman | 0.016 s | 0.019 s (1.20×) | 0.046 s (2.90×) | — | 0.032 s (2.03×) |
| bfs | 0.014 s | 0.017 s (1.28×) | 0.030 s (2.25×) | — | 0.027 s (1.96×) |
| bigfact | 0.273 s | 0.276 s (1.01×) | 0.465 s (1.70×) | — | 0.466 s (1.70×) |
| bigmul | 0.310 s | 0.310 s (1.00×) | 0.318 s (1.02×) | — | 0.107 s (0.35×) |
| bipartite | 0.013 s | 0.031 s (2.34×) | 0.032 s (2.46×) | — | 0.025 s (1.93×) |
| bitpack | 0.029 s | 0.027 s (0.92×) | 0.039 s (1.32×) | — | 0.028 s (0.95×) |
| bitset | 0.042 s | 0.043 s (1.01×) | 0.043 s (1.01×) | — | 0.022 s (0.51×) |
| blackscholes | 0.630 s | 0.640 s (1.02×) | 0.787 s (1.25×) | — | 0.316 s (0.50×) |
| bloom | 0.032 s | 0.031 s (0.97×) | 0.053 s (1.65×) | — | 0.048 s (1.49×) |
| brainf | 0.020 s | 0.024 s (1.22×) | 0.026 s (1.32×) | — | 0.026 s (1.32×) |
| bsearch | 0.349 s | 0.230 s (0.66×) | 0.264 s (0.76×) | — | 0.123 s (0.35×) |
| bwt | 0.161 s | 0.045 s (0.28×) | 0.101 s (0.63×) | — | 0.048 s (0.30×) |
| catalan | 0.178 s | 0.199 s (1.12×) | 0.121 s (0.68×) | — | 0.160 s (0.90×) |
| chacha20 | 0.017 s | 0.023 s (1.30×) | 0.030 s (1.71×) | — | 0.020 s (1.15×) |
| coins | 0.127 s | 0.136 s (1.07×) | 0.138 s (1.08×) | — | 0.143 s (1.12×) |
| collatz | 0.456 s | 0.463 s (1.02×) | 0.495 s (1.09×) | — | 0.185 s (0.41×) |
| components | 0.017 s | 0.018 s (1.07×) | 0.019 s (1.14×) | — | 0.021 s (1.26×) |
| coprime | 0.348 s | 0.336 s (0.97×) | 0.373 s (1.07×) | — | 0.161 s (0.46×) |
| crc32 | 0.029 s | 0.029 s (1.00×) | 0.028 s (0.99×) | — | 0.027 s (0.93×) |
| crc64 | 0.028 s | 0.027 s (0.99×) | 0.028 s (1.01×) | — | 0.027 s (0.98×) |
| csv | 0.077 s | 0.053 s (0.68×) | 0.139 s (1.80×) | — | 0.079 s (1.02×) |
| dct | 0.152 s | 0.185 s (1.21×) | 0.272 s (1.78×) | — | 0.135 s (0.88×) |
| deflate | 0.169 s | 0.223 s (1.32×) | 0.189 s (1.12×) | — | 0.183 s (1.08×) |
| diff | 0.045 s | 0.059 s (1.32×) | 0.082 s (1.84×) | — | 0.037 s (0.82×) |
| dither | 0.152 s | 0.150 s (0.99×) | 0.203 s (1.34×) | — | 0.092 s (0.60×) |
| expr | 0.090 s | 0.090 s (1.00×) | 0.168 s (1.87×) | — | 0.065 s (0.72×) |
| fenwick | 0.071 s | 0.071 s (0.99×) | 0.070 s (0.98×) | — | 0.046 s (0.64×) |
| fft | 0.121 s | 0.131 s (1.09×) | 0.091 s (0.75×) | — | 0.060 s (0.50×) |
| fft_map | 0.135 s | 0.123 s (0.91×) | 0.412 s (3.04×) | — | 0.220 s (1.63×) |
| fib | 0.127 s | 0.133 s (1.04×) | 0.145 s (1.14×) | 0.053 s (0.41×) | 0.049 s (0.39×) |
| fibmod | 0.312 s | 0.324 s (1.04×) | 0.229 s (0.73×) | — | 0.089 s (0.28×) |
| filters | 0.179 s | 0.184 s (1.03×) | 0.118 s (0.66×) | 0.106 s (0.59×) | 0.058 s (0.32×) |
| filters_stencil | 0.179 s | 0.184 s (1.03×) | 0.115 s (0.65×) | — | 0.062 s (0.35×) |
| flood | 0.075 s | 0.085 s (1.13×) | 0.091 s (1.21×) | — | 0.091 s (1.21×) |
| floyd | 0.314 s | 0.144 s (0.46×) | 0.117 s (0.37×) | — | 0.070 s (0.22×) |
| fnv1a | 0.016 s | 0.017 s (1.03×) | 0.017 s (1.02×) | — | 0.016 s (1.00×) |
| gauss | 0.186 s | 0.187 s (1.01×) | 0.209 s (1.13×) | — | 0.205 s (1.11×) |
| gridcheck | 0.114 s | 0.103 s (0.90×) | 0.089 s (0.78×) | — | 0.089 s (0.78×) |
| hashmap | 0.050 s | 0.051 s (1.02×) | 0.070 s (1.40×) | — | 0.053 s (1.07×) |
| headers | 0.054 s | 0.058 s (1.09×) | 0.080 s (1.50×) | — | 0.055 s (1.02×) |
| heap | 0.094 s | 0.114 s (1.21×) | 0.124 s (1.32×) | — | 0.120 s (1.28×) |
| heat | 0.413 s | 0.511 s (1.24×) | 0.687 s (1.66×) | — | 0.406 s (0.98×) |
| histeq | 0.107 s | 0.102 s (0.96×) | 0.104 s (0.97×) | — | 0.043 s (0.40×) |
| http | 0.296 s | 0.403 s (1.36×) | 0.497 s (1.68×) | — | 0.507 s (1.72×) |
| http_echo | 0.662 s | 0.903 s (1.36×) | 0.883 s (1.33×) | — | 0.767 s (1.16×) |
| http_parse | 0.083 s | 0.049 s (0.59×) | 0.117 s (1.41×) | — | 0.098 s (1.19×) |
| http_route | 0.519 s | 0.648 s (1.25×) | 0.853 s (1.64×) | — | 0.746 s (1.44×) |
| huffman | 0.005 s | 0.006 s (1.01×) | 0.010 s (1.80×) | — | 0.011 s (2.07×) |
| hull | 0.258 s | 0.092 s (0.36×) | 0.104 s (0.40×) | — | 0.092 s (0.36×) |
| ini | 0.081 s | 0.078 s (0.96×) | 0.189 s (2.33×) | — | 0.125 s (1.54×) |
| integral | 0.179 s | 0.175 s (0.98×) | 0.234 s (1.31×) | — | 0.144 s (0.81×) |
| intervals | 0.210 s | 0.070 s (0.33×) | 0.038 s (0.18×) | — | 0.034 s (0.16×) |
| ising | 0.167 s | 0.163 s (0.97×) | 0.092 s (0.55×) | — | 0.048 s (0.29×) |
| json | 0.229 s | 0.147 s (0.64×) | 0.172 s (0.75×) | — | 0.158 s (0.69×) |
| kmeans | 0.667 s | 0.481 s (0.72×) | 0.623 s (0.93×) | — | 0.474 s (0.71×) |
| kmp | 0.092 s | 0.090 s (0.98×) | 0.119 s (1.29×) | — | 0.095 s (1.03×) |
| knapsack | 0.094 s | 0.097 s (1.04×) | 0.104 s (1.11×) | — | 0.147 s (1.57×) |
| knight | 0.328 s | 0.547 s (1.67×) | 0.877 s (2.67×) | — | 0.359 s (1.09×) |
| langton | 0.132 s | 0.134 s (1.02×) | 0.274 s (2.08×) | — | 0.274 s (2.08×) |
| lcs | 0.830 s | 0.808 s (0.97×) | 0.354 s (0.43×) | — | 0.359 s (0.43×) |
| levenshtein | 0.052 s | 0.066 s (1.26×) | 0.162 s (3.11×) | — | 0.063 s (1.21×) |
| life | 0.550 s | 0.819 s (1.49×) | 1.255 s (2.28×) | — | 0.446 s (0.81×) |
| lis | 0.184 s | 0.092 s (0.50×) | 0.099 s (0.54×) | — | 0.105 s (0.57×) |
| lisp | 0.131 s | 0.101 s (0.78×) | 0.153 s (1.17×) | — | 0.071 s (0.55×) |
| lru | 0.029 s | 0.029 s (1.01×) | 0.034 s (1.17×) | — | 0.034 s (1.17×) |
| lu | 0.090 s | 0.092 s (1.01×) | 0.045 s (0.50×) | — | 0.025 s (0.28×) |
| lz77 | 0.003 s | 0.004 s (1.16×) | 0.007 s (2.23×) | — | 0.007 s (2.03×) |
| lzw | 0.050 s | 0.041 s (0.82×) | 0.052 s (1.04×) | — | 0.043 s (0.87×) |
| manacher | 0.036 s | 0.036 s (1.01×) | 0.033 s (0.92×) | — | 0.032 s (0.90×) |
| mandelbrot | 0.626 s | 0.662 s (1.06×) | 0.446 s (0.71×) | 0.251 s (0.40×) | 0.190 s (0.30×) |
| mapcount | 0.039 s | 0.086 s (2.19×) | 0.078 s (1.97×) | — | 0.053 s (1.35×) |
| markdown | 0.127 s | 0.191 s (1.51×) | 0.397 s (3.14×) | — | 0.235 s (1.86×) |
| matchain | 0.023 s | 0.024 s (1.08×) | 0.056 s (2.44×) | — | 0.057 s (2.52×) |
| matmul | 0.216 s | 0.221 s (1.02×) | 0.030 s (0.14×) | 0.334 s (1.54×) | 0.031 s (0.14×) |
| maze | 0.012 s | 0.021 s (1.75×) | 0.015 s (1.25×) | — | 0.016 s (1.33×) |
| md5 | 0.037 s | 0.031 s (0.85×) | 0.034 s (0.93×) | — | 0.026 s (0.70×) |
| millerrabin | 0.494 s | 0.512 s (1.04×) | 1.217 s (2.46×) | — | 0.554 s (1.12×) |
| montecarlo | 0.316 s | 0.231 s (0.73×) | 0.332 s (1.05×) | — | 0.132 s (0.42×) |
| mst | 0.135 s | 0.053 s (0.39×) | 0.056 s (0.41×) | — | 0.054 s (0.40×) |
| murmur3 | 0.010 s | 0.010 s (1.01×) | 0.012 s (1.23×) | — | 0.016 s (1.61×) |
| nbody | 0.045 s | 0.066 s (1.45×) | 0.052 s (1.14×) | — | 0.043 s (0.96×) |
| nqueens | 1.069 s | 1.059 s (0.99×) | 1.070 s (1.00×) | — | 0.429 s (0.40×) |
| numparse | 0.201 s | 0.218 s (1.09×) | 0.240 s (1.19×) | — | 0.185 s (0.92×) |
| pagerank | 0.082 s | 0.040 s (0.49×) | 0.115 s (1.39×) | — | 0.051 s (0.62×) |
| partitions | 0.074 s | 0.067 s (0.90×) | 0.063 s (0.84×) | — | 0.065 s (0.88×) |
| paths | 0.051 s | 0.053 s (1.04×) | 0.054 s (1.05×) | 0.035 s (0.69×) | 0.054 s (1.05×) |
| pip | 0.411 s | 0.532 s (1.29×) | 0.658 s (1.60×) | — | 0.250 s (0.61×) |
| polyeval | 0.117 s | 0.122 s (1.05×) | 0.110 s (0.94×) | — | 0.048 s (0.41×) |
| prefix_sum | 0.143 s | 0.261 s (1.83×) | 0.149 s (1.05×) | 0.108 s (0.75×) | 0.110 s (0.77×) |
| qoi | 0.024 s | 0.029 s (1.20×) | 0.042 s (1.77×) | 0.020 s (0.85×) | 0.026 s (1.08×) |
| radix | 0.083 s | 0.080 s (0.96×) | 0.137 s (1.65×) | — | 0.125 s (1.51×) |
| randwalk | 0.267 s | 0.273 s (1.02×) | 0.206 s (0.77×) | — | 0.090 s (0.34×) |
| rangemin | 0.218 s | 0.208 s (0.96×) | 0.245 s (1.12×) | — | 0.127 s (0.59×) |
| records | 0.015 s | 0.039 s (2.64×) | 0.015 s (1.01×) | 0.040 s (2.67×) | 0.016 s (1.05×) |
| regex | 0.066 s | 0.071 s (1.09×) | 0.095 s (1.45×) | — | 0.051 s (0.78×) |
| rle | 0.030 s | 0.026 s (0.86×) | 0.108 s (3.62×) | — | 0.052 s (1.74×) |
| roman | 0.071 s | 0.128 s (1.82×) | 0.180 s (2.55×) | — | 0.080 s (1.14×) |
| rotate | 0.304 s | 0.400 s (1.31×) | 0.370 s (1.22×) | — | 0.148 s (0.49×) |
| rule110 | 0.443 s | 0.502 s (1.13×) | 0.716 s (1.61×) | — | 0.589 s (1.33×) |
| sandpile | 0.521 s | 0.683 s (1.31×) | 0.639 s (1.23×) | — | 0.623 s (1.20×) |
| scale | 0.181 s | 0.294 s (1.62×) | 0.168 s (0.93×) | 0.177 s (0.98×) | 0.067 s (0.37×) |
| segments | 0.107 s | 0.170 s (1.60×) | 0.096 s (0.89×) | — | 0.036 s (0.34×) |
| select | 0.753 s | 0.838 s (1.11×) | 0.709 s (0.94×) | — | 0.361 s (0.48×) |
| semver | 0.281 s | 0.287 s (1.02×) | 0.408 s (1.45×) | — | 0.216 s (0.77×) |
| sha1 | 0.028 s | 0.029 s (1.05×) | 0.032 s (1.16×) | — | 0.031 s (1.13×) |
| sha256 | 0.017 s | 0.018 s (1.04×) | 0.020 s (1.13×) | — | 0.020 s (1.15×) |
| shuffle | 0.119 s | 0.092 s (0.77×) | 0.101 s (0.85×) | — | 0.098 s (0.82×) |
| sieve | 0.222 s | 0.243 s (1.10×) | 0.648 s (2.92×) | — | 0.230 s (1.03×) |
| siphash | 0.036 s | 0.037 s (1.03×) | 0.048 s (1.33×) | — | 0.021 s (0.57×) |
| sort | 1.038 s | 0.167 s (0.16×) | 0.101 s (0.10×) | 0.138 s (0.13×) | 0.073 s (0.07×) |
| soundex | 0.189 s | 0.153 s (0.81×) | 0.192 s (1.02×) | — | 0.084 s (0.44×) |
| sudoku | 0.261 s | 0.249 s (0.95×) | 0.614 s (2.35×) | — | 0.399 s (1.53×) |
| sum_of_squares | 0.030 s | 0.045 s (1.50×) | 0.017 s (0.57×) | 0.036 s (1.20×) | 0.008 s (0.28×) |
| template | 0.103 s | 0.163 s (1.58×) | 0.243 s (2.36×) | — | 0.114 s (1.11×) |
| tokenize | 0.039 s | 0.030 s (0.78×) | 0.041 s (1.05×) | — | 0.022 s (0.57×) |
| topo | 0.020 s | 0.042 s (2.06×) | 0.041 s (2.02×) | — | 0.027 s (1.32×) |
| totient | 0.151 s | 0.163 s (1.08×) | 0.182 s (1.20×) | — | 0.186 s (1.23×) |
| traffic | 0.255 s | 0.300 s (1.17×) | 0.253 s (0.99×) | — | 0.251 s (0.98×) |
| translit | 0.024 s | 0.033 s (1.35×) | 0.048 s (1.96×) | — | 0.044 s (1.83×) |
| tree | 0.317 s | 0.352 s (1.11×) | 0.160 s (0.51×) | 0.238 s (0.75×) | 0.081 s (0.26×) |
| trie | 0.025 s | 0.035 s (1.40×) | 0.043 s (1.73×) | — | 0.036 s (1.42×) |
| tsp | 0.147 s | 0.283 s (1.93×) | 0.369 s (2.52×) | — | 0.146 s (0.99×) |
| ui | — | — | 0.026 s | — | 0.023 s |
| url | 0.114 s | 0.096 s (0.84×) | 0.255 s (2.23×) | — | 0.094 s (0.82×) |
| utf8 | 0.051 s | 0.059 s (1.17×) | 0.071 s (1.41×) | — | 0.029 s (0.57×) |
| varint | 0.044 s | 0.047 s (1.08×) | 0.061 s (1.38×) | — | 0.056 s (1.28×) |
| vm | 0.014 s | 0.015 s (1.09×) | 0.022 s (1.53×) | — | 0.022 s (1.55×) |
| wordfreq | 0.081 s | 0.047 s (0.58×) | 0.157 s (1.94×) | — | 0.127 s (1.57×) |
| wordwrap | 0.053 s | 0.134 s (2.51×) | 0.137 s (2.56×) | — | 0.123 s (2.31×) |
| xmltags | 0.073 s | 0.048 s (0.66×) | 0.189 s (2.61×) | — | 0.106 s (1.46×) |
| xxhash32 | 0.007 s | 0.010 s (1.39×) | 0.017 s (2.46×) | — | 0.012 s (1.73×) |
| xxhash64 | 0.011 s | 0.009 s (0.84×) | 0.010 s (0.92×) | — | 0.008 s (0.76×) |
| zalgo | 0.023 s | 0.026 s (1.14×) | 0.028 s (1.20×) | — | 0.022 s (0.94×) |

How this was measured: 2026-12-29 21:36 UTC, a GitHub-hosted runner (shared), Apple M1 (Virtual), 3 cores, 7.0 GB of memory, Darwin 24.6.0 (Darwin Kernel Version 24.6.0: Sun Oct 11 23:44:11 PDT 2026; root:xnu-11417.140.6); commit 69bd10e8fa88, mimic 0.4.8 (69bd10e8f, LLVM 23.1.4); C: clang version 23.1.4, -O3 -mcpu=native; Rust: rustc 1.101.0 (4fe83d837 2026-12-22), -C opt-level=3 -C target-cpu=native; best of 5 runs after a warm-up; Python 3.15.3 for the runner.

**Windows x86-64** (AMD64 Family 26 Model 2 Stepping 1, AuthenticAMD, Windows 2025Server, 4 cores, load average 0.0 at the end)

| Benchmark | C | Rust | Mimic, 1 core | Rust + Rayon, all cores | Mimic, all cores |
|---|---|---|---|---|---|
| adler32 | 0.023 s | 0.023 s (1.00×) | 0.030 s (1.31×) | — | 0.030 s (1.33×) |
| aho | 0.021 s | 0.017 s (0.79×) | 0.049 s (2.31×) | — | 0.077 s (3.66×) |
| anagram | 0.042 s | 0.045 s (1.08×) | 0.057 s (1.38×) | — | 0.043 s (1.04×) |
| backprop | 0.116 s | — | 0.119 s (1.03×) | — | 0.083 s (0.71×) |
| base32 | 0.008 s | 0.017 s (2.06×) | 0.017 s (2.05×) | — | 0.013 s (1.58×) |
| base64 | 0.010 s | 0.012 s (1.19×) | 0.030 s (2.95×) | — | 0.024 s (2.33×) |
| bellman | 0.015 s | 0.014 s (0.94×) | 0.052 s (3.53×) | — | 0.028 s (1.87×) |
| bfs | 0.015 s | 0.020 s (1.33×) | 0.034 s (2.29×) | — | 0.030 s (1.99×) |
| bigfact | 0.138 s | 0.138 s (1.00×) | 0.138 s (1.00×) | — | 0.137 s (0.99×) |
| bigmul | 0.067 s | 0.079 s (1.18×) | 0.096 s (1.43×) | — | 0.052 s (0.77×) |
| bipartite | 0.018 s | 0.031 s (1.72×) | 0.028 s (1.57×) | — | 0.021 s (1.14×) |
| bitpack | 0.022 s | 0.020 s (0.90×) | 0.035 s (1.56×) | — | 0.030 s (1.35×) |
| bitset | 0.015 s | 0.015 s (1.00×) | 0.016 s (1.03×) | — | 0.013 s (0.81×) |
| blackscholes | 0.810 s | 0.424 s (0.52×) | 0.845 s (1.04×) | — | 0.330 s (0.41×) |
| bloom | 0.031 s | 0.031 s (1.01×) | 0.034 s (1.11×) | — | 0.031 s (1.02×) |
| brainf | 0.015 s | 0.014 s (0.93×) | 0.018 s (1.24×) | — | 0.017 s (1.17×) |
| bsearch | 0.649 s | 0.523 s (0.81×) | 0.296 s (0.46×) | — | 0.139 s (0.21×) |
| bwt | 0.169 s | 0.052 s (0.30×) | 0.114 s (0.68×) | — | 0.040 s (0.24×) |
| catalan | 0.044 s | 0.175 s (3.97×) | 0.040 s (0.90×) | — | 0.056 s (1.26×) |
| chacha20 | 0.020 s | 0.022 s (1.13×) | 0.044 s (2.22×) | — | 0.019 s (0.94×) |
| coins | 0.099 s | 0.098 s (0.99×) | 0.104 s (1.06×) | — | 0.106 s (1.07×) |
| collatz | 0.326 s | 0.326 s (1.00×) | 0.370 s (1.13×) | — | 0.099 s (0.30×) |
| components | 0.017 s | 0.027 s (1.52×) | 0.017 s (0.97×) | — | 0.016 s (0.94×) |
| coprime | 0.373 s | 0.360 s (0.97×) | 0.361 s (0.97×) | — | 0.144 s (0.39×) |
| crc32 | 0.022 s | 0.021 s (0.97×) | 0.020 s (0.94×) | — | 0.022 s (1.01×) |
| crc64 | 0.021 s | 0.021 s (0.97×) | 0.020 s (0.96×) | — | 0.021 s (0.98×) |
| csv | 0.065 s | 0.043 s (0.66×) | 0.144 s (2.21×) | — | 0.092 s (1.40×) |
| dct | 0.091 s | 0.097 s (1.06×) | 0.235 s (2.59×) | — | 0.137 s (1.50×) |
| deflate | 0.177 s | 0.234 s (1.32×) | 0.201 s (1.14×) | — | 0.191 s (1.08×) |
| diff | 0.036 s | 0.072 s (1.99×) | 0.057 s (1.58×) | — | 0.033 s (0.91×) |
| dither | 0.103 s | 0.085 s (0.82×) | 0.131 s (1.27×) | — | 0.063 s (0.61×) |
| expr | 0.130 s | 0.082 s (0.63×) | 0.121 s (0.93×) | — | 0.056 s (0.43×) |
| fenwick | 0.113 s | 0.105 s (0.92×) | 0.110 s (0.97×) | — | 0.095 s (0.84×) |
| fft | 0.155 s | 0.152 s (0.98×) | 0.109 s (0.70×) | — | 0.096 s (0.62×) |
| fft_map | 0.162 s | 0.152 s (0.93×) | 0.437 s (2.70×) | — | 0.221 s (1.36×) |
| fib | 0.080 s | 0.084 s (1.05×) | 0.081 s (1.02×) | 0.032 s (0.41×) | 0.037 s (0.46×) |
| fibmod | 0.248 s | 0.250 s (1.01×) | 0.196 s (0.79×) | — | 0.057 s (0.23×) |
| filters | 0.133 s | 0.103 s (0.77×) | 0.119 s (0.89×) | 0.095 s (0.72×) | 0.053 s (0.40×) |
| filters_stencil | 0.130 s | 0.105 s (0.81×) | 0.099 s (0.77×) | — | 0.044 s (0.34×) |
| flood | 0.072 s | 0.091 s (1.27×) | 0.083 s (1.16×) | — | 0.082 s (1.15×) |
| floyd | 0.168 s | 0.046 s (0.27×) | 0.084 s (0.50×) | — | 0.052 s (0.31×) |
| fnv1a | 0.013 s | 0.013 s (1.02×) | 0.012 s (0.97×) | — | 0.013 s (1.06×) |
| gauss | 0.068 s | 0.071 s (1.04×) | 0.052 s (0.76×) | — | 0.040 s (0.59×) |
| gridcheck | 0.185 s | 0.180 s (0.97×) | 0.118 s (0.63×) | — | 0.116 s (0.62×) |
| hashmap | 0.066 s | 0.069 s (1.06×) | 0.071 s (1.08×) | — | 0.054 s (0.83×) |
| headers | 0.051 s | 0.059 s (1.15×) | 0.080 s (1.57×) | — | 0.058 s (1.13×) |
| heap | 0.084 s | 0.108 s (1.27×) | 0.081 s (0.96×) | — | 0.083 s (0.98×) |
| heat | 0.076 s | 0.358 s (4.71×) | 0.601 s (7.92×) | — | 0.307 s (4.04×) |
| histeq | 0.039 s | 0.035 s (0.90×) | 0.057 s (1.48×) | — | 0.036 s (0.94×) |
| http | — | 0.486 s | 0.539 s | — | 0.370 s |
| http_echo | — | 0.695 s | 0.682 s | — | 0.536 s |
| http_parse | 0.124 s | 0.039 s (0.31×) | 0.126 s (1.02×) | — | 0.105 s (0.85×) |
| http_route | — | 0.619 s | 0.694 s | — | 0.522 s |
| huffman | 0.006 s | 0.006 s (0.98×) | 0.009 s (1.55×) | — | 0.011 s (1.97×) |
| hull | 0.266 s | 0.078 s (0.29×) | 0.094 s (0.35×) | — | 0.086 s (0.32×) |
| ini | 0.081 s | 0.085 s (1.06×) | 0.186 s (2.30×) | — | 0.121 s (1.50×) |
| integral | 0.100 s | 0.105 s (1.05×) | 0.468 s (4.66×) | — | 0.187 s (1.86×) |
| intervals | 0.229 s | 0.064 s (0.28×) | 0.038 s (0.17×) | — | 0.030 s (0.13×) |
| ising | 0.124 s | 0.116 s (0.94×) | 0.083 s (0.67×) | — | 0.051 s (0.41×) |
| json | 0.388 s | 0.258 s (0.67×) | 0.138 s (0.35×) | — | 0.134 s (0.35×) |
| kmeans | 0.531 s | 0.568 s (1.07×) | 0.512 s (0.97×) | — | 0.271 s (0.51×) |
| kmp | 0.075 s | 0.036 s (0.48×) | 0.063 s (0.84×) | — | 0.083 s (1.12×) |
| knapsack | 0.082 s | 0.082 s (1.00×) | 0.044 s (0.54×) | — | 0.044 s (0.54×) |
| knight | 0.319 s | 0.442 s (1.39×) | 0.559 s (1.75×) | — | 0.240 s (0.75×) |
| langton | 0.185 s | 0.183 s (0.99×) | 0.159 s (0.86×) | — | 0.159 s (0.86×) |
| lcs | 0.191 s | 0.230 s (1.20×) | 0.285 s (1.49×) | — | 0.281 s (1.47×) |
| levenshtein | 0.102 s | 0.055 s (0.54×) | 0.089 s (0.88×) | — | 0.040 s (0.39×) |
| life | 0.424 s | 0.615 s (1.45×) | 1.366 s (3.22×) | — | 0.546 s (1.29×) |
| lis | 0.205 s | 0.192 s (0.94×) | 0.089 s (0.44×) | — | 0.090 s (0.44×) |
| lisp | 0.116 s | 0.099 s (0.85×) | 0.169 s (1.46×) | — | 0.088 s (0.76×) |
| lru | 0.022 s | 0.023 s (1.04×) | 0.026 s (1.16×) | — | 0.028 s (1.23×) |
| lu | 0.042 s | 0.038 s (0.91×) | 0.029 s (0.70×) | — | 0.028 s (0.68×) |
| lz77 | 0.004 s | 0.005 s (1.09×) | 0.008 s (1.83×) | — | 0.008 s (1.79×) |
| lzw | 0.032 s | 0.032 s (1.03×) | 0.038 s (1.20×) | — | 0.037 s (1.17×) |
| manacher | 0.031 s | 0.033 s (1.07×) | 0.028 s (0.93×) | — | 0.028 s (0.92×) |
| mandelbrot | 0.417 s | 0.424 s (1.02×) | 0.128 s (0.31×) | 0.131 s (0.31×) | 0.040 s (0.10×) |
| mapcount | 0.038 s | 0.048 s (1.27×) | 0.054 s (1.41×) | — | 0.047 s (1.24×) |
| markdown | 0.124 s | 0.181 s (1.46×) | 0.319 s (2.57×) | — | 0.155 s (1.25×) |
| matchain | 0.016 s | 0.018 s (1.14×) | 0.043 s (2.66×) | — | 0.032 s (1.99×) |
| matmul | 0.085 s | 0.084 s (0.99×) | 0.044 s (0.51×) | 0.259 s (3.04×) | 0.028 s (0.33×) |
| maze | 0.014 s | 0.023 s (1.62×) | 0.015 s (1.08×) | — | 0.015 s (1.07×) |
| md5 | 0.020 s | 0.023 s (1.17×) | 0.020 s (1.02×) | — | 0.020 s (1.00×) |
| millerrabin | 0.445 s | 0.509 s (1.14×) | 0.768 s (1.73×) | — | 0.231 s (0.52×) |
| montecarlo | 0.061 s | 0.062 s (1.02×) | 0.063 s (1.03×) | — | 0.030 s (0.49×) |
| mst | 0.141 s | 0.048 s (0.34×) | 0.050 s (0.36×) | — | 0.043 s (0.30×) |
| murmur3 | 0.007 s | 0.007 s (1.09×) | 0.008 s (1.17×) | — | 0.008 s (1.27×) |
| nbody | 0.067 s | 0.075 s (1.13×) | 0.045 s (0.67×) | — | 0.043 s (0.65×) |
| nqueens | 0.952 s | 0.986 s (1.04×) | 0.964 s (1.01×) | — | 0.362 s (0.38×) |
| numparse | 0.169 s | 0.255 s (1.51×) | 0.191 s (1.13×) | — | 0.153 s (0.90×) |
| pagerank | 0.081 s | 0.035 s (0.44×) | 0.079 s (0.97×) | — | 0.036 s (0.44×) |
| partitions | 0.058 s | 0.054 s (0.93×) | 0.058 s (0.99×) | — | 0.060 s (1.04×) |
| paths | 0.045 s | 0.043 s (0.96×) | 0.045 s (1.00×) | 0.028 s (0.61×) | 0.045 s (1.00×) |
| pip | 0.266 s | 0.370 s (1.39×) | 0.305 s (1.15×) | — | 0.148 s (0.56×) |
| polyeval | 0.100 s | 0.099 s (1.00×) | 0.099 s (0.99×) | — | 0.036 s (0.36×) |
| prefix_sum | 0.158 s | 0.323 s (2.05×) | 0.158 s (1.00×) | 0.104 s (0.66×) | 0.107 s (0.68×) |
| qoi | 0.016 s | 0.024 s (1.44×) | 0.028 s (1.73×) | 0.016 s (1.01×) | 0.020 s (1.21×) |
| radix | 0.068 s | 0.069 s (1.02×) | 0.112 s (1.65×) | — | 0.105 s (1.56×) |
| randwalk | 0.060 s | 0.060 s (1.00×) | 0.083 s (1.38×) | — | 0.039 s (0.65×) |
| rangemin | 0.165 s | 0.167 s (1.01×) | 0.242 s (1.47×) | — | 0.109 s (0.66×) |
| records | 0.015 s | 0.077 s (5.28×) | 0.015 s (1.03×) | 0.043 s (2.93×) | 0.011 s (0.72×) |
| regex | 0.037 s | 0.046 s (1.25×) | 0.046 s (1.24×) | — | 0.024 s (0.66×) |
| rle | 0.011 s | 0.013 s (1.15×) | 0.032 s (2.88×) | — | 0.032 s (2.87×) |
| roman | 0.053 s | 0.147 s (2.78×) | 0.139 s (2.62×) | — | 0.059 s (1.12×) |
| rotate | 0.125 s | 0.161 s (1.29×) | 0.145 s (1.16×) | — | 0.077 s (0.62×) |
| rule110 | 0.245 s | 0.261 s (1.06×) | 1.397 s (5.70×) | — | 0.744 s (3.03×) |
| sandpile | 0.100 s | 0.577 s (5.79×) | 0.400 s (4.01×) | — | 0.395 s (3.97×) |
| scale | 0.317 s | 0.356 s (1.12×) | 0.147 s (0.46×) | 0.257 s (0.81×) | 0.071 s (0.22×) |
| segments | 0.060 s | 0.061 s (1.02×) | 0.079 s (1.31×) | — | 0.039 s (0.65×) |
| select | 0.606 s | 0.689 s (1.14×) | 0.454 s (0.75×) | — | 0.256 s (0.42×) |
| semver | 0.259 s | 0.263 s (1.02×) | 0.323 s (1.25×) | — | 0.169 s (0.65×) |
| sha1 | 0.011 s | 0.012 s (1.13×) | 0.017 s (1.61×) | — | 0.017 s (1.60×) |
| sha256 | 0.009 s | 0.010 s (1.14×) | 0.013 s (1.51×) | — | 0.013 s (1.52×) |
| shuffle | 0.112 s | 0.113 s (1.01×) | 0.120 s (1.07×) | — | 0.120 s (1.07×) |
| sieve | 0.111 s | 0.128 s (1.14×) | 0.303 s (2.72×) | — | 0.124 s (1.12×) |
| siphash | 0.027 s | 0.027 s (1.00×) | 0.011 s (0.39×) | — | 0.007 s (0.27×) |
| sort | 1.198 s | 0.155 s (0.13×) | 0.092 s (0.08×) | 0.091 s (0.08×) | 0.088 s (0.07×) |
| soundex | 0.169 s | 0.197 s (1.16×) | 0.163 s (0.96×) | — | 0.082 s (0.48×) |
| sudoku | 0.200 s | 0.227 s (1.14×) | 0.306 s (1.53×) | — | 0.201 s (1.01×) |
| sum_of_squares | 0.012 s | 0.020 s (1.69×) | 0.008 s (0.69×) | 0.013 s (1.10×) | 0.006 s (0.51×) |
| template | 0.074 s | 0.137 s (1.85×) | 0.183 s (2.47×) | — | 0.111 s (1.50×) |
| tokenize | 0.050 s | 0.026 s (0.51×) | 0.029 s (0.59×) | — | 0.017 s (0.33×) |
| topo | 0.023 s | 0.030 s (1.33×) | 0.045 s (1.98×) | — | 0.032 s (1.41×) |
| totient | 0.176 s | 0.177 s (1.01×) | 0.190 s (1.08×) | — | 0.194 s (1.10×) |
| traffic | 0.067 s | 0.631 s (9.39×) | 0.250 s (3.73×) | — | 0.147 s (2.18×) |
| translit | 0.014 s | 0.020 s (1.41×) | 0.037 s (2.64×) | — | 0.035 s (2.52×) |
| tree | 0.824 s | 0.890 s (1.08×) | 0.192 s (0.23×) | 0.556 s (0.67×) | 0.110 s (0.13×) |
| trie | 0.020 s | 0.039 s (1.92×) | 0.042 s (2.11×) | — | 0.033 s (1.62×) |
| tsp | 0.174 s | 0.228 s (1.31×) | 0.344 s (1.97×) | — | 0.152 s (0.87×) |
| ui | — | — | 0.029 s | — | 0.023 s |
| url | 0.159 s | 0.066 s (0.42×) | 0.180 s (1.13×) | — | 0.082 s (0.52×) |
| utf8 | 0.048 s | 0.054 s (1.12×) | 0.063 s (1.31×) | — | 0.023 s (0.49×) |
| varint | 0.030 s | 0.037 s (1.21×) | 0.048 s (1.58×) | — | 0.044 s (1.47×) |
| vm | 0.010 s | 0.014 s (1.37×) | 0.017 s (1.67×) | — | 0.016 s (1.61×) |
| wordfreq | 0.083 s | 0.041 s (0.49×) | 0.106 s (1.27×) | — | 0.097 s (1.17×) |
| wordwrap | 0.045 s | 0.164 s (3.60×) | 0.133 s (2.93×) | — | 0.122 s (2.70×) |
| xmltags | 0.058 s | 0.037 s (0.63×) | 0.168 s (2.90×) | — | 0.101 s (1.75×) |
| xxhash32 | 0.005 s | 0.006 s (1.06×) | 0.007 s (1.24×) | — | 0.007 s (1.35×) |
| xxhash64 | 0.005 s | 0.006 s (1.11×) | 0.007 s (1.37×) | — | 0.008 s (1.46×) |
| zalgo | 0.016 s | 0.020 s (1.29×) | 0.022 s (1.39×) | — | 0.020 s (1.31×) |

How this was measured: 2026-12-29 21:34 UTC, a GitHub-hosted runner (shared), AMD64 Family 26 Model 2 Stepping 1, AuthenticAMD, 4 cores, Windows 2025Server (10.0.26100); commit 69bd10e8fa88, mimic 0.4.8 (69bd10e8f, LLVM 23.1.4); C: clang version 23.1.4, -O3 -march=native; Rust: rustc 1.101.0 (4fe83d837 2026-12-22), -C opt-level=3 -C target-cpu=native; best of 5 runs after a warm-up; Python 3.12.10 for the runner.

### The whole corpus on CI machines (0.4.7, 2026-12-27)

All benchmarks of the corpus on GitHub's CI machines, run [52116849232](https://github.com/mimiccodes/mimic/actions/runs/52116849232): best of 5 runs after a warm-up; each ratio is to C (below 1.0 is faster than C). C and Rust run their sequential versions on one core; Rust + Rayon is the parallel Rust version, where there is one.

Against 0.4.6 (the same kind of machines, [phase pages](https://github.com/mimiccodes/mimic/tree/bench/phases/0.4.6)), Mimic's ratio to C, geometric mean over every benchmark measured in both:

| System | 0.4.6, 1 core | 0.4.7, 1 core | 0.4.6, all cores | 0.4.7, all cores |
|---|---|---|---|---|
| Linux x86-64 | 1.22× | 1.23× | 0.81× | 0.81× |
| macOS arm64 | 1.31× | 1.32× | 0.87× | 0.85× |
| Windows x86-64 | 1.26× | 1.29× | 0.88× | 0.91× |

0.4.7 added features (sized whole numbers, bit syntax, DEFLATE, swizzles, named dimensions) more than speed, and the corpus is level with 0.4.6: no benchmark is faster or slower by more than 10% on all three systems. The Windows machine of this run is an AMD Family 26 (Zen 5), where 0.4.6's was a Family 25 (Zen 3), so the Windows comparison is across two kinds of processor. Two benchmarks are new in 0.4.7 (`deflate`, `headers`) and are not in the comparison.

The held-out set on 0.4.7, on a dedicated AWS c7a.4xlarge (nightly built from 0043c5b; at least 10 rounds a program; run [52094248193](https://github.com/mimiccodes/mimic/actions/runs/52094248193)): Mimic on one core against C, geometric mean 1.26× (1.27× taking each program's median over its rounds; 1.21× against the system's C compiler, gcc 13.3, -O3 -march=native). The slowest: `polynomial` 2.44×, `brackets` 2.10×, `bfsgrid` 2.06×, `mergesort` 1.94×, `caesar` 1.92×. The stage's goal (at most 1.5×, no program above 3×) is met.

**Linux x86-64** (AMD EPYC 7763 64-Core Processor, Linux 7.0.0-1020-azure, 4 cores, load average 1.5 at the end)

| Benchmark | C | Rust | Mimic, 1 core | Rust + Rayon, all cores | Mimic, all cores |
|---|---|---|---|---|---|
| adler32 | 0.033 s | 0.033 s (1.01×) | 0.046 s (1.41×) | — | 0.046 s (1.39×) |
| aho | 0.026 s | 0.025 s (0.97×) | 0.078 s (2.96×) | — | 0.071 s (2.72×) |
| anagram | 0.073 s | 0.062 s (0.85×) | 0.080 s (1.10×) | — | 0.061 s (0.83×) |
| backprop | 0.312 s | — | 0.273 s (0.87×) | — | 0.211 s (0.68×) |
| base32 | 0.018 s | 0.035 s (1.95×) | 0.027 s (1.53×) | — | 0.015 s (0.85×) |
| base64 | 0.019 s | 0.022 s (1.14×) | 0.049 s (2.57×) | — | 0.031 s (1.62×) |
| bellman | 0.020 s | 0.024 s (1.19×) | 0.081 s (4.12×) | — | 0.038 s (1.93×) |
| bfs | 0.024 s | 0.038 s (1.54×) | 0.043 s (1.76×) | — | 0.032 s (1.29×) |
| bigfact | 0.203 s | 0.196 s (0.97×) | 0.179 s (0.88×) | — | 0.179 s (0.88×) |
| bigmul | 0.222 s | 0.225 s (1.01×) | 0.242 s (1.09×) | — | 0.126 s (0.57×) |
| bipartite | 0.017 s | 0.038 s (2.16×) | 0.037 s (2.14×) | — | 0.026 s (1.49×) |
| bitpack | 0.058 s | 0.058 s (1.00×) | 0.044 s (0.76×) | — | 0.028 s (0.48×) |
| bitset | 0.044 s | 0.044 s (0.99×) | 0.040 s (0.91×) | — | 0.022 s (0.49×) |
| blackscholes | 1.438 s | 0.946 s (0.66×) | 1.504 s (1.05×) | — | 0.542 s (0.38×) |
| bloom | 0.040 s | 0.041 s (1.01×) | 0.062 s (1.54×) | — | 0.053 s (1.33×) |
| brainf | 0.026 s | 0.036 s (1.39×) | 0.034 s (1.31×) | — | 0.034 s (1.31×) |
| bsearch | 0.795 s | 0.655 s (0.82×) | 0.380 s (0.48×) | — | 0.173 s (0.22×) |
| bwt | 0.167 s | 0.056 s (0.34×) | 0.134 s (0.80×) | — | 0.050 s (0.30×) |
| catalan | 0.289 s | 0.272 s (0.94×) | 0.163 s (0.56×) | — | 0.174 s (0.60×) |
| chacha20 | 0.022 s | 0.026 s (1.18×) | 0.037 s (1.67×) | — | 0.023 s (1.06×) |
| coins | 0.184 s | 0.183 s (1.00×) | 0.162 s (0.88×) | — | 0.162 s (0.88×) |
| collatz | 0.428 s | 0.434 s (1.01×) | 0.848 s (1.98×) | — | 0.327 s (0.77×) |
| components | 0.018 s | 0.020 s (1.09×) | 0.021 s (1.17×) | — | 0.020 s (1.10×) |
| coprime | 0.424 s | 0.424 s (1.00×) | 0.425 s (1.00×) | — | 0.144 s (0.34×) |
| crc32 | 0.027 s | 0.027 s (1.00×) | 0.029 s (1.07×) | — | 0.028 s (1.04×) |
| crc64 | 0.027 s | 0.027 s (1.01×) | 0.025 s (0.92×) | — | 0.025 s (0.91×) |
| csv | 0.078 s | 0.065 s (0.83×) | 0.140 s (1.80×) | — | 0.084 s (1.08×) |
| dct | 0.151 s | 0.235 s (1.55×) | 0.389 s (2.57×) | — | 0.195 s (1.29×) |
| deflate | 0.236 s | 0.326 s (1.38×) | 0.277 s (1.17×) | — | 0.265 s (1.12×) |
| diff | 0.056 s | 0.065 s (1.16×) | 0.103 s (1.83×) | — | 0.051 s (0.91×) |
| dither | 0.176 s | 0.122 s (0.69×) | 0.285 s (1.62×) | — | 0.093 s (0.53×) |
| expr | 0.149 s | 0.098 s (0.65×) | 0.193 s (1.29×) | — | 0.090 s (0.60×) |
| fenwick | 0.073 s | 0.074 s (1.03×) | 0.085 s (1.17×) | — | 0.060 s (0.83×) |
| fft | 0.243 s | 0.239 s (0.98×) | 0.165 s (0.68×) | — | 0.118 s (0.49×) |
| fft_map | 0.242 s | 0.242 s (1.00×) | 1.079 s (4.45×) | — | 0.428 s (1.77×) |
| fib | 0.112 s | 0.120 s (1.07×) | 0.101 s (0.89×) | 0.046 s (0.40×) | 0.046 s (0.41×) |
| fibmod | 0.335 s | 0.337 s (1.01×) | 0.263 s (0.78×) | — | 0.074 s (0.22×) |
| filters | 0.299 s | 0.281 s (0.94×) | 0.184 s (0.62×) | 0.154 s (0.52×) | 0.086 s (0.29×) |
| filters_stencil | 0.297 s | 0.281 s (0.94×) | 0.174 s (0.59×) | — | 0.076 s (0.26×) |
| flood | 0.118 s | 0.121 s (1.03×) | 0.118 s (1.00×) | — | 0.113 s (0.95×) |
| floyd | 0.250 s | 0.169 s (0.67×) | 0.133 s (0.53×) | — | 0.088 s (0.35×) |
| fnv1a | 0.017 s | 0.017 s (1.00×) | 0.018 s (1.09×) | — | 0.017 s (1.05×) |
| gauss | 0.366 s | 0.351 s (0.96×) | 0.188 s (0.51×) | — | 0.107 s (0.29×) |
| gridcheck | 0.269 s | 0.212 s (0.79×) | 0.147 s (0.55×) | — | 0.148 s (0.55×) |
| hashmap | 0.088 s | 0.092 s (1.04×) | 0.090 s (1.02×) | — | 0.063 s (0.71×) |
| headers | 0.088 s | 0.097 s (1.11×) | 0.186 s (2.13×) | — | 0.088 s (1.01×) |
| heap | 0.123 s | 0.140 s (1.14×) | 0.138 s (1.13×) | — | 0.136 s (1.11×) |
| heat | 0.315 s | 0.512 s (1.63×) | 1.000 s (3.18×) | — | 0.523 s (1.66×) |
| histeq | 0.085 s | 0.088 s (1.04×) | 0.120 s (1.42×) | — | 0.070 s (0.83×) |
| http | 0.371 s | 0.684 s (1.85×) | 0.529 s (1.43×) | — | 0.438 s (1.18×) |
| http_echo | 0.553 s | 1.033 s (1.87×) | 0.712 s (1.29×) | — | 0.632 s (1.14×) |
| http_parse | 0.072 s | 0.062 s (0.87×) | 0.128 s (1.80×) | — | 0.111 s (1.55×) |
| http_route | 0.526 s | 0.879 s (1.67×) | 0.726 s (1.38×) | — | 0.611 s (1.16×) |
| huffman | 0.004 s | 0.005 s (1.09×) | 0.011 s (2.44×) | — | 0.013 s (3.02×) |
| hull | 0.474 s | 0.135 s (0.28×) | 0.137 s (0.29×) | — | 0.114 s (0.24×) |
| ini | 0.068 s | 0.093 s (1.36×) | 0.219 s (3.22×) | — | 0.149 s (2.19×) |
| integral | 0.354 s | 0.354 s (1.00×) | 0.427 s (1.21×) | — | 0.137 s (0.39×) |
| intervals | 0.340 s | 0.113 s (0.33×) | 0.051 s (0.15×) | — | 0.032 s (0.09×) |
| ising | 0.185 s | 0.175 s (0.94×) | 0.156 s (0.84×) | — | 0.082 s (0.44×) |
| json | 0.325 s | 0.256 s (0.79×) | 0.203 s (0.62×) | — | 0.189 s (0.58×) |
| kmeans | 0.747 s | 0.476 s (0.64×) | 0.729 s (0.98×) | — | 0.380 s (0.51×) |
| kmp | 0.096 s | 0.049 s (0.51×) | 0.097 s (1.01×) | — | 0.083 s (0.86×) |
| knapsack | 0.127 s | 0.127 s (1.00×) | 0.060 s (0.47×) | — | 0.079 s (0.62×) |
| knight | 0.442 s | 0.675 s (1.53×) | 0.906 s (2.05×) | — | 0.438 s (0.99×) |
| langton | 0.146 s | 0.144 s (0.98×) | 0.208 s (1.42×) | — | 0.207 s (1.42×) |
| lcs | 0.551 s | 0.533 s (0.97×) | 0.398 s (0.72×) | — | 0.397 s (0.72×) |
| levenshtein | 0.131 s | 0.065 s (0.49×) | 0.137 s (1.05×) | — | 0.066 s (0.50×) |
| life | 0.598 s | 0.868 s (1.45×) | 1.753 s (2.93×) | — | 0.696 s (1.16×) |
| lis | 0.237 s | 0.214 s (0.90×) | 0.110 s (0.46×) | — | 0.110 s (0.46×) |
| lisp | 0.169 s | 0.131 s (0.78×) | 0.196 s (1.16×) | — | 0.104 s (0.61×) |
| lru | 0.033 s | 0.038 s (1.15×) | 0.042 s (1.27×) | — | 0.042 s (1.27×) |
| lu | 0.087 s | 0.087 s (1.00×) | 0.057 s (0.66×) | — | 0.042 s (0.49×) |
| lz77 | 0.003 s | 0.003 s (1.23×) | 0.010 s (3.41×) | — | 0.010 s (3.48×) |
| lzw | 0.059 s | 0.058 s (0.98×) | 0.073 s (1.23×) | — | 0.060 s (1.01×) |
| manacher | 0.050 s | 0.052 s (1.04×) | 0.040 s (0.79×) | — | 0.037 s (0.73×) |
| mandelbrot | 0.577 s | 0.654 s (1.13×) | 0.429 s (0.74×) | 0.180 s (0.31×) | 0.185 s (0.32×) |
| mapcount | 0.051 s | 0.079 s (1.55×) | 0.076 s (1.49×) | — | 0.077 s (1.51×) |
| markdown | 0.116 s | 0.187 s (1.61×) | 0.373 s (3.22×) | — | 0.201 s (1.74×) |
| matchain | 0.030 s | 0.029 s (0.97×) | 0.068 s (2.25×) | — | 0.048 s (1.59×) |
| matmul | 0.197 s | 0.197 s (1.00×) | 0.058 s (0.29×) | 0.529 s (2.68×) | 0.033 s (0.17×) |
| maze | 0.014 s | 0.021 s (1.48×) | 0.019 s (1.34×) | — | 0.018 s (1.28×) |
| md5 | 0.027 s | 0.027 s (0.99×) | 0.032 s (1.18×) | — | 0.029 s (1.08×) |
| millerrabin | 0.582 s | 0.671 s (1.15×) | 0.979 s (1.68×) | — | 0.289 s (0.50×) |
| montecarlo | 0.568 s | 0.585 s (1.03×) | 0.569 s (1.00×) | — | 0.238 s (0.42×) |
| mst | 0.184 s | 0.066 s (0.36×) | 0.067 s (0.37×) | — | 0.058 s (0.31×) |
| murmur3 | 0.009 s | 0.009 s (1.01×) | 0.012 s (1.35×) | — | 0.011 s (1.26×) |
| nbody | 0.100 s | 0.111 s (1.12×) | 0.064 s (0.65×) | — | 0.064 s (0.65×) |
| nqueens | 1.135 s | 1.144 s (1.01×) | 1.313 s (1.16×) | — | 0.434 s (0.38×) |
| numparse | 0.216 s | 0.309 s (1.43×) | 0.244 s (1.13×) | — | 0.175 s (0.81×) |
| pagerank | 0.113 s | 0.055 s (0.49×) | 0.116 s (1.03×) | — | 0.049 s (0.44×) |
| partitions | 0.112 s | 0.098 s (0.87×) | 0.098 s (0.88×) | — | 0.098 s (0.88×) |
| paths | 0.052 s | 0.060 s (1.15×) | 0.060 s (1.14×) | 0.038 s (0.72×) | 0.060 s (1.14×) |
| pip | 0.378 s | 0.324 s (0.86×) | 0.569 s (1.50×) | — | 0.272 s (0.72×) |
| polyeval | 0.141 s | 0.143 s (1.02×) | 0.144 s (1.02×) | — | 0.056 s (0.40×) |
| prefix_sum | 0.437 s | 0.483 s (1.10×) | 0.108 s (0.25×) | 0.255 s (0.58×) | 0.097 s (0.22×) |
| qoi | 0.027 s | 0.037 s (1.37×) | 0.064 s (2.40×) | 0.027 s (1.00×) | 0.053 s (1.98×) |
| radix | 0.134 s | 0.137 s (1.03×) | 0.189 s (1.41×) | — | 0.166 s (1.24×) |
| randwalk | 0.230 s | 0.230 s (1.00×) | 0.411 s (1.78×) | — | 0.181 s (0.79×) |
| rangemin | 0.300 s | 0.360 s (1.20×) | 0.320 s (1.07×) | — | 0.181 s (0.60×) |
| records | 0.026 s | 0.082 s (3.15×) | 0.035 s (1.35×) | 0.053 s (2.05×) | 0.022 s (0.84×) |
| regex | 0.053 s | 0.064 s (1.21×) | 0.061 s (1.16×) | — | 0.033 s (0.63×) |
| rle | 0.025 s | 0.026 s (1.04×) | 0.057 s (2.28×) | — | 0.052 s (2.11×) |
| roman | 0.072 s | 0.167 s (2.31×) | 0.177 s (2.44×) | — | 0.081 s (1.13×) |
| rotate | 0.276 s | 0.370 s (1.34×) | 0.297 s (1.08×) | — | 0.165 s (0.60×) |
| rule110 | 0.360 s | 0.590 s (1.64×) | 1.872 s (5.20×) | — | 0.988 s (2.74×) |
| sandpile | 0.284 s | 0.765 s (2.70×) | 0.710 s (2.50×) | — | 0.710 s (2.50×) |
| scale | 0.211 s | 0.491 s (2.33×) | 0.279 s (1.32×) | 0.340 s (1.61×) | 0.136 s (0.64×) |
| segments | 0.165 s | 0.156 s (0.95×) | 0.136 s (0.83×) | — | 0.068 s (0.41×) |
| select | 0.889 s | 1.236 s (1.39×) | 0.656 s (0.74×) | — | 0.303 s (0.34×) |
| semver | 0.317 s | 0.341 s (1.08×) | 0.412 s (1.30×) | — | 0.214 s (0.68×) |
| sha1 | 0.013 s | 0.014 s (1.11×) | 0.027 s (2.12×) | — | 0.026 s (2.01×) |
| sha256 | 0.010 s | 0.011 s (1.06×) | 0.019 s (1.87×) | — | 0.019 s (1.94×) |
| shuffle | 0.147 s | 0.151 s (1.03×) | 0.130 s (0.89×) | — | 0.125 s (0.85×) |
| sieve | 0.163 s | 0.187 s (1.15×) | 0.464 s (2.85×) | — | 0.216 s (1.33×) |
| siphash | 0.037 s | 0.037 s (1.00×) | 0.023 s (0.62×) | — | 0.010 s (0.28×) |
| sort | 0.893 s | 0.229 s (0.26×) | 0.135 s (0.15×) | 0.140 s (0.16×) | 0.076 s (0.09×) |
| soundex | 0.246 s | 0.171 s (0.70×) | 0.269 s (1.09×) | — | 0.134 s (0.54×) |
| sudoku | 0.245 s | 0.299 s (1.22×) | 0.719 s (2.93×) | — | 0.483 s (1.97×) |
| sum_of_squares | 0.031 s | 0.059 s (1.88×) | 0.014 s (0.45×) | 0.076 s (2.44×) | 0.007 s (0.24×) |
| template | 0.109 s | 0.161 s (1.49×) | 0.246 s (2.27×) | — | 0.152 s (1.40×) |
| tokenize | 0.040 s | 0.032 s (0.81×) | 0.040 s (1.01×) | — | 0.022 s (0.56×) |
| topo | 0.028 s | 0.034 s (1.18×) | 0.067 s (2.36×) | — | 0.045 s (1.57×) |
| totient | 0.192 s | 0.192 s (1.00×) | 0.161 s (0.84×) | — | 0.159 s (0.83×) |
| traffic | 0.444 s | 0.901 s (2.03×) | 0.457 s (1.03×) | — | 0.257 s (0.58×) |
| translit | 0.025 s | 0.043 s (1.74×) | 0.070 s (2.84×) | — | 0.068 s (2.77×) |
| tree | 0.516 s | 0.601 s (1.17×) | 0.183 s (0.36×) | 0.443 s (0.86×) | 0.089 s (0.17×) |
| trie | 0.043 s | 0.036 s (0.82×) | 0.045 s (1.05×) | — | 0.032 s (0.75×) |
| tsp | 0.227 s | 0.298 s (1.31×) | 0.521 s (2.29×) | — | 0.228 s (1.00×) |
| ui | — | — | 0.067 s | — | 0.050 s |
| url | 0.096 s | 0.105 s (1.10×) | 0.271 s (2.84×) | — | 0.129 s (1.35×) |
| utf8 | 0.057 s | 0.068 s (1.20×) | 0.086 s (1.50×) | — | 0.031 s (0.55×) |
| varint | 0.071 s | 0.089 s (1.26×) | 0.121 s (1.71×) | — | 0.111 s (1.58×) |
| vm | 0.016 s | 0.022 s (1.34×) | 0.027 s (1.68×) | — | 0.027 s (1.69×) |
| wordfreq | 0.153 s | 0.057 s (0.37×) | 0.162 s (1.06×) | — | 0.123 s (0.80×) |
| wordwrap | 0.053 s | 0.205 s (3.90×) | 0.156 s (2.96×) | — | 0.142 s (2.70×) |
| xmltags | 0.070 s | 0.055 s (0.78×) | 0.192 s (2.73×) | — | 0.127 s (1.81×) |
| xxhash32 | 0.007 s | 0.007 s (1.00×) | 0.011 s (1.59×) | — | 0.011 s (1.51×) |
| xxhash64 | 0.007 s | 0.007 s (1.04×) | 0.007 s (1.00×) | — | 0.006 s (0.91×) |
| zalgo | 0.032 s | 0.039 s (1.19×) | 0.031 s (0.95×) | — | 0.023 s (0.72×) |

How this was measured: 2026-12-27 14:01 UTC, a GitHub-hosted runner (shared), AMD EPYC 7763 64-Core Processor, 4 cores, 15.6 GB of memory, Linux 7.0.0-1020-azure (#21~24.04.2-Ubuntu SMP PREEMPT Tue Nov 10 01:36:36 UTC 2026); commit 08269f119691, mimic 0.4.7 (08269f119, LLVM 23.1.4); C: clang version 23.1.4, -O3 -march=native; Rust: rustc 1.101.0 (4fe83d837 2026-12-22), -C opt-level=3 -C target-cpu=native; best of 5 runs after a warm-up; Python 3.12.3 for the runner.

**macOS arm64** (Apple M1 (Virtual), Darwin 24.6.0, 3 cores, load average 1.4 at the end)

| Benchmark | C | Rust | Mimic, 1 core | Rust + Rayon, all cores | Mimic, all cores |
|---|---|---|---|---|---|
| adler32 | 0.034 s | 0.033 s (0.98×) | 0.053 s (1.56×) | — | 0.057 s (1.70×) |
| aho | 0.022 s | 0.022 s (1.00×) | 0.061 s (2.73×) | — | 0.080 s (3.61×) |
| anagram | 0.039 s | 0.039 s (0.99×) | 0.055 s (1.40×) | — | 0.050 s (1.27×) |
| backprop | 0.442 s | — | 0.350 s (0.79×) | — | 0.296 s (0.67×) |
| base32 | 0.015 s | 0.022 s (1.43×) | 0.025 s (1.65×) | — | 0.015 s (0.96×) |
| base64 | 0.013 s | 0.015 s (1.16×) | 0.073 s (5.76×) | — | 0.036 s (2.87×) |
| bellman | 0.017 s | 0.019 s (1.13×) | 0.052 s (3.05×) | — | 0.029 s (1.71×) |
| bfs | 0.019 s | 0.023 s (1.23×) | 0.047 s (2.48×) | — | 0.031 s (1.66×) |
| bigfact | 0.286 s | 0.292 s (1.02×) | 0.482 s (1.69×) | — | 0.496 s (1.74×) |
| bigmul | 0.328 s | 0.355 s (1.08×) | 0.323 s (0.98×) | — | 0.111 s (0.34×) |
| bipartite | 0.013 s | 0.031 s (2.35×) | 0.031 s (2.35×) | — | 0.036 s (2.71×) |
| bitpack | 0.030 s | 0.031 s (1.04×) | 0.048 s (1.63×) | — | 0.022 s (0.74×) |
| bitset | 0.045 s | 0.045 s (1.00×) | 0.045 s (1.00×) | — | 0.017 s (0.39×) |
| blackscholes | 0.663 s | 0.705 s (1.06×) | 0.830 s (1.25×) | — | 0.325 s (0.49×) |
| bloom | 0.050 s | 0.038 s (0.76×) | 0.075 s (1.50×) | — | 0.070 s (1.40×) |
| brainf | 0.022 s | 0.024 s (1.10×) | 0.028 s (1.29×) | — | 0.027 s (1.26×) |
| bsearch | 0.354 s | 0.311 s (0.88×) | 0.253 s (0.71×) | — | 0.096 s (0.27×) |
| bwt | 0.142 s | 0.046 s (0.32×) | 0.104 s (0.73×) | — | 0.046 s (0.33×) |
| catalan | 0.183 s | 0.198 s (1.08×) | 0.125 s (0.68×) | — | 0.139 s (0.76×) |
| chacha20 | 0.019 s | 0.025 s (1.29×) | 0.040 s (2.05×) | — | 0.018 s (0.93×) |
| coins | 0.124 s | 0.137 s (1.11×) | 0.136 s (1.10×) | — | 0.136 s (1.10×) |
| collatz | 0.442 s | 0.443 s (1.00×) | 0.463 s (1.05×) | — | 0.164 s (0.37×) |
| components | 0.015 s | 0.016 s (1.04×) | 0.018 s (1.19×) | — | 0.017 s (1.11×) |
| coprime | 0.356 s | 0.340 s (0.96×) | 0.372 s (1.04×) | — | 0.131 s (0.37×) |
| crc32 | 0.027 s | 0.027 s (1.00×) | 0.032 s (1.18×) | — | 0.029 s (1.08×) |
| crc64 | 0.026 s | 0.027 s (1.03×) | 0.027 s (1.03×) | — | 0.026 s (0.97×) |
| csv | 0.074 s | 0.050 s (0.68×) | 0.142 s (1.91×) | — | 0.100 s (1.34×) |
| dct | 0.163 s | 0.200 s (1.23×) | 0.291 s (1.78×) | — | 0.125 s (0.77×) |
| deflate | 0.166 s | 0.218 s (1.31×) | 0.209 s (1.26×) | — | 0.183 s (1.10×) |
| diff | 0.042 s | 0.061 s (1.46×) | 0.082 s (1.96×) | — | 0.033 s (0.78×) |
| dither | 0.153 s | 0.157 s (1.02×) | 0.267 s (1.74×) | — | 0.085 s (0.55×) |
| expr | 0.095 s | 0.091 s (0.95×) | 0.175 s (1.84×) | — | 0.060 s (0.63×) |
| fenwick | 0.070 s | 0.071 s (1.02×) | 0.076 s (1.09×) | — | 0.051 s (0.73×) |
| fft | 0.176 s | 0.214 s (1.22×) | 0.134 s (0.76×) | — | 0.079 s (0.45×) |
| fft_map | 0.131 s | 0.115 s (0.87×) | 0.360 s (2.74×) | — | 0.208 s (1.58×) |
| fib | 0.117 s | 0.121 s (1.03×) | 0.143 s (1.22×) | 0.051 s (0.44×) | 0.051 s (0.44×) |
| fibmod | 0.295 s | 0.283 s (0.96×) | 0.212 s (0.72×) | — | 0.078 s (0.26×) |
| filters | 0.165 s | 0.187 s (1.13×) | 0.129 s (0.78×) | 0.086 s (0.52×) | 0.052 s (0.32×) |
| filters_stencil | 0.196 s | 0.195 s (1.00×) | 0.123 s (0.63×) | — | 0.065 s (0.33×) |
| flood | 0.087 s | 0.095 s (1.09×) | 0.110 s (1.27×) | — | 0.105 s (1.21×) |
| floyd | 0.349 s | 0.183 s (0.52×) | 0.121 s (0.35×) | — | 0.156 s (0.45×) |
| fnv1a | 0.017 s | 0.019 s (1.12×) | 0.027 s (1.55×) | — | 0.025 s (1.44×) |
| gauss | 0.200 s | 0.233 s (1.16×) | 0.196 s (0.98×) | — | 0.107 s (0.53×) |
| gridcheck | 0.108 s | 0.101 s (0.93×) | 0.088 s (0.81×) | — | 0.091 s (0.84×) |
| hashmap | 0.052 s | 0.064 s (1.25×) | 0.092 s (1.78×) | — | 0.069 s (1.33×) |
| headers | 0.059 s | 0.059 s (1.01×) | 0.262 s (4.45×) | — | 0.119 s (2.02×) |
| heap | 0.084 s | 0.119 s (1.42×) | 0.108 s (1.29×) | — | 0.122 s (1.45×) |
| heat | 0.440 s | 0.501 s (1.14×) | 0.660 s (1.50×) | — | 0.260 s (0.59×) |
| histeq | 0.106 s | 0.099 s (0.94×) | 0.104 s (0.99×) | — | 0.040 s (0.38×) |
| http | 0.225 s | 0.397 s (1.76×) | 0.514 s (2.29×) | — | 0.478 s (2.13×) |
| http_echo | 0.464 s | 0.521 s (1.12×) | 0.925 s (2.00×) | — | 0.794 s (1.71×) |
| http_parse | 0.098 s | 0.059 s (0.61×) | 0.134 s (1.37×) | — | 0.112 s (1.15×) |
| http_route | 0.409 s | 0.505 s (1.24×) | 0.644 s (1.57×) | — | 0.677 s (1.65×) |
| huffman | 0.007 s | 0.007 s (1.08×) | 0.009 s (1.35×) | — | 0.010 s (1.46×) |
| hull | 0.236 s | 0.087 s (0.37×) | 0.113 s (0.48×) | — | 0.084 s (0.36×) |
| ini | 0.083 s | 0.090 s (1.09×) | 0.210 s (2.53×) | — | 0.134 s (1.62×) |
| integral | 0.202 s | 0.194 s (0.96×) | 0.269 s (1.33×) | — | 0.156 s (0.77×) |
| intervals | 0.210 s | 0.072 s (0.35×) | 0.042 s (0.20×) | — | 0.039 s (0.18×) |
| ising | 0.169 s | 0.164 s (0.97×) | 0.094 s (0.55×) | — | 0.063 s (0.38×) |
| json | 0.233 s | 0.151 s (0.65×) | 0.192 s (0.82×) | — | 0.168 s (0.72×) |
| kmeans | 0.674 s | 0.488 s (0.72×) | 0.713 s (1.06×) | — | 0.513 s (0.76×) |
| kmp | 0.093 s | 0.092 s (0.98×) | 0.121 s (1.30×) | — | 0.112 s (1.20×) |
| knapsack | 0.096 s | 0.105 s (1.10×) | 0.109 s (1.13×) | — | 0.165 s (1.72×) |
| knight | 0.344 s | 0.562 s (1.63×) | 0.877 s (2.55×) | — | 0.316 s (0.92×) |
| langton | 0.135 s | 0.134 s (0.99×) | 0.282 s (2.09×) | — | 0.261 s (1.93×) |
| lcs | 0.806 s | 0.872 s (1.08×) | 0.374 s (0.46×) | — | 0.392 s (0.49×) |
| levenshtein | 0.058 s | 0.073 s (1.25×) | 0.198 s (3.41×) | — | 0.080 s (1.38×) |
| life | 0.607 s | 0.851 s (1.40×) | 1.312 s (2.16×) | — | 0.479 s (0.79×) |
| lis | 0.188 s | 0.095 s (0.51×) | 0.103 s (0.55×) | — | 0.103 s (0.55×) |
| lisp | 0.124 s | 0.098 s (0.79×) | 0.158 s (1.28×) | — | 0.074 s (0.60×) |
| lru | 0.025 s | 0.030 s (1.19×) | 0.036 s (1.45×) | — | 0.033 s (1.34×) |
| lu | 0.094 s | 0.096 s (1.03×) | 0.043 s (0.46×) | — | 0.025 s (0.26×) |
| lz77 | 0.003 s | 0.004 s (1.37×) | 0.007 s (2.11×) | — | 0.006 s (2.06×) |
| lzw | 0.043 s | 0.039 s (0.92×) | 0.061 s (1.43×) | — | 0.050 s (1.16×) |
| manacher | 0.033 s | 0.035 s (1.08×) | 0.031 s (0.94×) | — | 0.029 s (0.88×) |
| mandelbrot | 0.656 s | 0.661 s (1.01×) | 0.394 s (0.60×) | 0.237 s (0.36×) | 0.144 s (0.22×) |
| mapcount | 0.039 s | 0.067 s (1.73×) | 0.078 s (2.02×) | — | 0.057 s (1.47×) |
| markdown | 0.129 s | 0.184 s (1.43×) | 0.384 s (2.97×) | — | 0.158 s (1.22×) |
| matchain | 0.023 s | 0.025 s (1.08×) | 0.056 s (2.45×) | — | 0.039 s (1.71×) |
| matmul | 0.205 s | 0.207 s (1.01×) | 0.030 s (0.14×) | 0.280 s (1.37×) | 0.031 s (0.15×) |
| maze | 0.013 s | 0.021 s (1.62×) | 0.014 s (1.11×) | — | 0.014 s (1.10×) |
| md5 | 0.037 s | 0.032 s (0.88×) | 0.033 s (0.90×) | — | 0.027 s (0.73×) |
| millerrabin | 0.501 s | 0.496 s (0.99×) | 1.246 s (2.49×) | — | 0.444 s (0.89×) |
| montecarlo | 0.287 s | 0.257 s (0.90×) | 0.328 s (1.14×) | — | 0.117 s (0.41×) |
| mst | 0.131 s | 0.052 s (0.40×) | 0.053 s (0.41×) | — | 0.047 s (0.36×) |
| murmur3 | 0.009 s | 0.009 s (1.00×) | 0.015 s (1.59×) | — | 0.013 s (1.41×) |
| nbody | 0.043 s | 0.055 s (1.27×) | 0.047 s (1.08×) | — | 0.047 s (1.07×) |
| nqueens | 1.035 s | 1.001 s (0.97×) | 1.047 s (1.01×) | — | 0.386 s (0.37×) |
| numparse | 0.178 s | 0.208 s (1.17×) | 0.234 s (1.31×) | — | 0.190 s (1.07×) |
| pagerank | 0.088 s | 0.041 s (0.47×) | 0.073 s (0.83×) | — | 0.041 s (0.47×) |
| partitions | 0.073 s | 0.065 s (0.89×) | 0.066 s (0.90×) | — | 0.065 s (0.88×) |
| paths | 0.052 s | 0.053 s (1.03×) | 0.060 s (1.16×) | 0.033 s (0.64×) | 0.064 s (1.25×) |
| pip | 0.422 s | 0.554 s (1.31×) | 0.640 s (1.52×) | — | 0.237 s (0.56×) |
| polyeval | 0.114 s | 0.129 s (1.13×) | 0.124 s (1.09×) | — | 0.048 s (0.42×) |
| prefix_sum | 0.133 s | 0.260 s (1.95×) | 0.118 s (0.88×) | 0.084 s (0.63×) | 0.074 s (0.55×) |
| qoi | 0.021 s | 0.026 s (1.22×) | 0.061 s (2.89×) | 0.017 s (0.81×) | 0.027 s (1.30×) |
| radix | 0.077 s | 0.079 s (1.02×) | 0.126 s (1.63×) | — | 0.100 s (1.29×) |
| randwalk | 0.260 s | 0.258 s (1.00×) | 0.199 s (0.76×) | — | 0.070 s (0.27×) |
| rangemin | 0.185 s | 0.193 s (1.05×) | 0.211 s (1.14×) | — | 0.095 s (0.52×) |
| records | 0.015 s | 0.037 s (2.39×) | 0.027 s (1.76×) | 0.034 s (2.23×) | 0.020 s (1.30×) |
| regex | 0.065 s | 0.065 s (0.99×) | 0.071 s (1.09×) | — | 0.034 s (0.53×) |
| rle | 0.019 s | 0.021 s (1.08×) | 0.051 s (2.66×) | — | 0.042 s (2.22×) |
| roman | 0.061 s | 0.126 s (2.08×) | 0.156 s (2.56×) | — | 0.057 s (0.94×) |
| rotate | 0.212 s | 0.358 s (1.69×) | 0.291 s (1.37×) | — | 0.109 s (0.51×) |
| rule110 | 0.429 s | 0.520 s (1.21×) | 0.756 s (1.76×) | — | 0.513 s (1.20×) |
| sandpile | 0.564 s | 0.696 s (1.24×) | 0.639 s (1.13×) | — | 0.628 s (1.11×) |
| scale | 0.184 s | 0.287 s (1.56×) | 0.168 s (0.91×) | 0.140 s (0.76×) | 0.064 s (0.35×) |
| segments | 0.103 s | 0.161 s (1.56×) | 0.100 s (0.97×) | — | 0.037 s (0.35×) |
| select | 0.673 s | 0.713 s (1.06×) | 0.573 s (0.85×) | — | 0.300 s (0.45×) |
| semver | 0.255 s | 0.222 s (0.87×) | 0.408 s (1.60×) | — | 0.186 s (0.73×) |
| sha1 | 0.024 s | 0.024 s (1.02×) | 0.036 s (1.52×) | — | 0.033 s (1.38×) |
| sha256 | 0.017 s | 0.018 s (1.05×) | 0.023 s (1.36×) | — | 0.024 s (1.41×) |
| shuffle | 0.111 s | 0.097 s (0.87×) | 0.117 s (1.05×) | — | 0.143 s (1.29×) |
| sieve | 0.196 s | 0.240 s (1.23×) | 0.785 s (4.01×) | — | 0.346 s (1.77×) |
| siphash | 0.041 s | 0.035 s (0.84×) | 0.049 s (1.20×) | — | 0.024 s (0.59×) |
| sort | 1.077 s | 0.180 s (0.17×) | 0.095 s (0.09×) | 0.118 s (0.11×) | 0.062 s (0.06×) |
| soundex | 0.188 s | 0.155 s (0.82×) | 0.212 s (1.13×) | — | 0.087 s (0.46×) |
| sudoku | 0.263 s | 0.245 s (0.93×) | 0.927 s (3.53×) | — | 0.648 s (2.47×) |
| sum_of_squares | 0.031 s | 0.050 s (1.61×) | 0.022 s (0.70×) | 0.044 s (1.41×) | 0.011 s (0.36×) |
| template | 0.121 s | 0.188 s (1.56×) | 0.351 s (2.91×) | — | 0.182 s (1.51×) |
| tokenize | 0.040 s | 0.034 s (0.83×) | 0.044 s (1.08×) | — | 0.022 s (0.55×) |
| topo | 0.020 s | 0.039 s (1.94×) | 0.047 s (2.33×) | — | 0.051 s (2.53×) |
| totient | 0.195 s | 0.148 s (0.76×) | 0.180 s (0.92×) | — | 0.196 s (1.00×) |
| traffic | 0.280 s | 0.313 s (1.12×) | 0.291 s (1.04×) | — | 0.168 s (0.60×) |
| translit | 0.029 s | 0.042 s (1.46×) | 0.049 s (1.70×) | — | 0.041 s (1.42×) |
| tree | 0.300 s | 0.348 s (1.16×) | 0.154 s (0.51×) | 0.193 s (0.64×) | 0.063 s (0.21×) |
| trie | 0.023 s | 0.036 s (1.55×) | 0.045 s (1.94×) | — | 0.040 s (1.72×) |
| tsp | 0.151 s | 0.285 s (1.89×) | 0.381 s (2.52×) | — | 0.147 s (0.97×) |
| ui | — | — | 0.048 s | — | 0.037 s |
| url | 0.095 s | 0.081 s (0.85×) | 0.245 s (2.57×) | — | 0.091 s (0.95×) |
| utf8 | 0.057 s | 0.066 s (1.17×) | 0.080 s (1.42×) | — | 0.032 s (0.57×) |
| varint | 0.039 s | 0.046 s (1.18×) | 0.080 s (2.05×) | — | 0.081 s (2.07×) |
| vm | 0.015 s | 0.016 s (1.06×) | 0.025 s (1.59×) | — | 0.024 s (1.58×) |
| wordfreq | 0.081 s | 0.048 s (0.59×) | 0.157 s (1.93×) | — | 0.125 s (1.54×) |
| wordwrap | 0.055 s | 0.168 s (3.04×) | 0.170 s (3.08×) | — | 0.130 s (2.36×) |
| xmltags | 0.075 s | 0.053 s (0.71×) | 0.206 s (2.76×) | — | 0.138 s (1.85×) |
| xxhash32 | 0.009 s | 0.009 s (0.92×) | 0.017 s (1.86×) | — | 0.013 s (1.41×) |
| xxhash64 | 0.006 s | 0.006 s (1.06×) | 0.009 s (1.57×) | — | 0.009 s (1.47×) |
| zalgo | 0.021 s | 0.026 s (1.24×) | 0.029 s (1.38×) | — | 0.021 s (0.99×) |

How this was measured: 2026-12-27 14:01 UTC, a GitHub-hosted runner (shared), Apple M1 (Virtual), 3 cores, 7.0 GB of memory, Darwin 24.6.0 (Darwin Kernel Version 24.6.0: Sun Oct 11 23:44:11 PDT 2026; root:xnu-11417.140.6); commit 08269f119691, mimic 0.4.7 (08269f119, LLVM 23.1.4); C: clang version 23.1.4, -O3 -mcpu=native; Rust: rustc 1.101.0 (4fe83d837 2026-12-22), -C opt-level=3 -C target-cpu=native; best of 5 runs after a warm-up; Python 3.15.3 for the runner.

**Windows x86-64** (AMD64 Family 26 Model 2 Stepping 1, AuthenticAMD, Windows 2025Server, 4 cores, load average 0.0 at the end)

| Benchmark | C | Rust | Mimic, 1 core | Rust + Rayon, all cores | Mimic, all cores |
|---|---|---|---|---|---|
| adler32 | 0.025 s | 0.025 s (1.01×) | 0.042 s (1.68×) | — | 0.044 s (1.73×) |
| aho | 0.025 s | 0.020 s (0.81×) | 0.054 s (2.19×) | — | 0.087 s (3.51×) |
| anagram | 0.046 s | 0.053 s (1.15×) | 0.064 s (1.39×) | — | 0.051 s (1.10×) |
| backprop | 0.124 s | — | 0.204 s (1.64×) | — | 0.145 s (1.17×) |
| base32 | 0.011 s | 0.020 s (1.90×) | 0.020 s (1.86×) | — | 0.016 s (1.51×) |
| base64 | 0.013 s | 0.015 s (1.17×) | 0.049 s (3.73×) | — | 0.043 s (3.23×) |
| bellman | 0.019 s | 0.018 s (0.98×) | 0.055 s (2.95×) | — | 0.030 s (1.61×) |
| bfs | 0.019 s | 0.027 s (1.41×) | 0.043 s (2.31×) | — | 0.037 s (1.98×) |
| bigfact | 0.145 s | 0.146 s (1.01×) | 0.143 s (0.99×) | — | 0.147 s (1.01×) |
| bigmul | 0.081 s | 0.104 s (1.28×) | 0.106 s (1.30×) | — | 0.058 s (0.71×) |
| bipartite | 0.025 s | 0.098 s (3.89×) | 0.046 s (1.83×) | — | 0.028 s (1.12×) |
| bitpack | 0.025 s | 0.025 s (0.97×) | 0.041 s (1.64×) | — | 0.038 s (1.50×) |
| bitset | 0.019 s | 0.019 s (1.00×) | 0.019 s (1.02×) | — | 0.015 s (0.81×) |
| blackscholes | 0.825 s | 0.428 s (0.52×) | 0.864 s (1.05×) | — | 0.336 s (0.41×) |
| bloom | 0.036 s | 0.037 s (1.03×) | 0.039 s (1.09×) | — | 0.039 s (1.08×) |
| brainf | 0.017 s | 0.016 s (0.93×) | 0.018 s (1.05×) | — | 0.018 s (1.06×) |
| bsearch | 0.656 s | 0.523 s (0.80×) | 0.311 s (0.47×) | — | 0.144 s (0.22×) |
| bwt | 0.169 s | 0.055 s (0.32×) | 0.116 s (0.69×) | — | 0.044 s (0.26×) |
| catalan | 0.047 s | 0.175 s (3.69×) | 0.041 s (0.88×) | — | 0.051 s (1.08×) |
| chacha20 | 0.022 s | 0.026 s (1.19×) | 0.061 s (2.74×) | — | 0.032 s (1.44×) |
| coins | 0.107 s | 0.107 s (1.00×) | 0.112 s (1.05×) | — | 0.111 s (1.03×) |
| collatz | 0.336 s | 0.333 s (0.99×) | 0.388 s (1.16×) | — | 0.100 s (0.30×) |
| components | 0.019 s | 0.027 s (1.46×) | 0.020 s (1.04×) | — | 0.018 s (0.94×) |
| coprime | 0.376 s | 0.354 s (0.94×) | 0.373 s (0.99×) | — | 0.136 s (0.36×) |
| crc32 | 0.023 s | 0.022 s (0.98×) | 0.031 s (1.35×) | — | 0.030 s (1.33×) |
| crc64 | 0.022 s | 0.022 s (1.03×) | 0.022 s (1.00×) | — | 0.024 s (1.13×) |
| csv | 0.070 s | 0.045 s (0.63×) | 0.163 s (2.32×) | — | 0.096 s (1.36×) |
| dct | 0.093 s | 0.103 s (1.11×) | 0.248 s (2.66×) | — | 0.149 s (1.60×) |
| deflate | 0.182 s | 0.243 s (1.33×) | 0.231 s (1.27×) | — | 0.223 s (1.23×) |
| diff | 0.040 s | 0.072 s (1.83×) | 0.076 s (1.91×) | — | 0.038 s (0.97×) |
| dither | 0.107 s | 0.090 s (0.84×) | 0.153 s (1.43×) | — | 0.084 s (0.79×) |
| expr | 0.138 s | 0.092 s (0.67×) | 0.132 s (0.96×) | — | 0.084 s (0.61×) |
| fenwick | 0.111 s | 0.109 s (0.98×) | 0.103 s (0.93×) | — | 0.093 s (0.84×) |
| fft | 0.168 s | 0.167 s (1.00×) | 0.153 s (0.91×) | — | 0.125 s (0.75×) |
| fft_map | 0.172 s | 0.161 s (0.94×) | 0.488 s (2.84×) | — | 0.238 s (1.38×) |
| fib | 0.082 s | 0.087 s (1.06×) | 0.085 s (1.04×) | 0.037 s (0.45×) | 0.039 s (0.47×) |
| fibmod | 0.253 s | 0.253 s (1.00×) | 0.200 s (0.79×) | — | 0.059 s (0.23×) |
| filters | 0.137 s | 0.106 s (0.77×) | 0.116 s (0.85×) | 0.099 s (0.72×) | 0.057 s (0.41×) |
| filters_stencil | 0.136 s | 0.105 s (0.77×) | 0.102 s (0.75×) | — | 0.046 s (0.34×) |
| flood | 0.075 s | 0.103 s (1.37×) | 0.084 s (1.12×) | — | 0.086 s (1.14×) |
| floyd | 0.171 s | 0.047 s (0.28×) | 0.093 s (0.54×) | — | 0.059 s (0.35×) |
| fnv1a | 0.014 s | 0.015 s (1.02×) | 0.024 s (1.64×) | — | 0.025 s (1.73×) |
| gauss | 0.071 s | 0.072 s (1.02×) | 0.052 s (0.73×) | — | 0.041 s (0.58×) |
| gridcheck | 0.198 s | 0.133 s (0.67×) | 0.117 s (0.59×) | — | 0.116 s (0.59×) |
| hashmap | 0.067 s | 0.078 s (1.15×) | 0.074 s (1.10×) | — | 0.063 s (0.94×) |
| headers | 0.053 s | 0.060 s (1.13×) | 0.157 s (2.96×) | — | 0.120 s (2.26×) |
| heap | 0.119 s | 0.128 s (1.07×) | 0.151 s (1.27×) | — | 0.154 s (1.30×) |
| heat | 0.089 s | 0.392 s (4.39×) | 0.651 s (7.30×) | — | 0.361 s (4.05×) |
| histeq | 0.045 s | 0.040 s (0.90×) | 0.078 s (1.73×) | — | 0.044 s (0.99×) |
| http | — | 0.516 s | 0.582 s | — | 0.401 s |
| http_echo | — | 0.812 s | 0.782 s | — | 0.633 s |
| http_parse | 0.138 s | 0.045 s (0.33×) | 0.147 s (1.07×) | — | 0.127 s (0.93×) |
| http_route | — | 0.703 s | 0.788 s | — | 0.591 s |
| huffman | 0.008 s | 0.008 s (1.03×) | 0.012 s (1.50×) | — | 0.015 s (1.98×) |
| hull | 0.295 s | 0.086 s (0.29×) | 0.105 s (0.36×) | — | 0.098 s (0.33×) |
| ini | 0.087 s | 0.098 s (1.13×) | 0.227 s (2.61×) | — | 0.153 s (1.77×) |
| integral | 0.125 s | 0.123 s (0.98×) | 0.513 s (4.10×) | — | 0.225 s (1.79×) |
| intervals | 0.246 s | 0.071 s (0.29×) | 0.044 s (0.18×) | — | 0.037 s (0.15×) |
| ising | 0.137 s | 0.122 s (0.89×) | 0.090 s (0.65×) | — | 0.055 s (0.40×) |
| json | 0.430 s | 0.279 s (0.65×) | 0.174 s (0.40×) | — | 0.164 s (0.38×) |
| kmeans | 0.581 s | 0.620 s (1.07×) | 0.560 s (0.96×) | — | 0.283 s (0.49×) |
| kmp | 0.079 s | 0.038 s (0.48×) | 0.066 s (0.84×) | — | 0.089 s (1.13×) |
| knapsack | 0.088 s | 0.089 s (1.01×) | 0.051 s (0.58×) | — | 0.045 s (0.51×) |
| knight | 0.335 s | 0.465 s (1.39×) | 0.593 s (1.77×) | — | 0.264 s (0.79×) |
| langton | 0.204 s | 0.198 s (0.97×) | 0.170 s (0.83×) | — | 0.170 s (0.83×) |
| lcs | 0.203 s | 0.233 s (1.15×) | 0.307 s (1.51×) | — | 0.301 s (1.49×) |
| levenshtein | 0.113 s | 0.060 s (0.53×) | 0.119 s (1.05×) | — | 0.048 s (0.42×) |
| life | 0.469 s | 0.664 s (1.42×) | 1.494 s (3.19×) | — | 0.597 s (1.27×) |
| lis | 0.224 s | 0.210 s (0.94×) | 0.099 s (0.44×) | — | 0.101 s (0.45×) |
| lisp | 0.129 s | 0.111 s (0.86×) | 0.209 s (1.62×) | — | 0.111 s (0.86×) |
| lru | 0.026 s | 0.027 s (1.01×) | 0.030 s (1.14×) | — | 0.031 s (1.17×) |
| lu | 0.047 s | 0.044 s (0.94×) | 0.038 s (0.82×) | — | 0.037 s (0.78×) |
| lz77 | 0.006 s | 0.007 s (1.06×) | 0.011 s (1.71×) | — | 0.011 s (1.75×) |
| lzw | 0.038 s | 0.039 s (1.01×) | 0.044 s (1.15×) | — | 0.043 s (1.13×) |
| manacher | 0.034 s | 0.036 s (1.06×) | 0.031 s (0.90×) | — | 0.032 s (0.94×) |
| mandelbrot | 0.440 s | 0.451 s (1.02×) | 0.143 s (0.32×) | 0.142 s (0.32×) | 0.047 s (0.11×) |
| mapcount | 0.041 s | 0.058 s (1.42×) | 0.078 s (1.90×) | — | 0.064 s (1.57×) |
| markdown | 0.139 s | 0.209 s (1.50×) | 0.346 s (2.49×) | — | 0.183 s (1.32×) |
| matchain | 0.019 s | 0.021 s (1.12×) | 0.044 s (2.34×) | — | 0.033 s (1.78×) |
| matmul | 0.088 s | 0.093 s (1.06×) | 0.054 s (0.61×) | 0.279 s (3.16×) | 0.035 s (0.40×) |
| maze | 0.019 s | 0.026 s (1.38×) | 0.021 s (1.12×) | — | 0.021 s (1.11×) |
| md5 | 0.024 s | 0.027 s (1.14×) | 0.022 s (0.93×) | — | 0.021 s (0.87×) |
| millerrabin | 0.471 s | 0.545 s (1.16×) | 0.808 s (1.72×) | — | 0.236 s (0.50×) |
| montecarlo | 0.063 s | 0.065 s (1.02×) | 0.064 s (1.01×) | — | 0.034 s (0.54×) |
| mst | 0.153 s | 0.053 s (0.35×) | 0.055 s (0.36×) | — | 0.050 s (0.33×) |
| murmur3 | 0.009 s | 0.009 s (0.99×) | 0.019 s (2.14×) | — | 0.020 s (2.23×) |
| nbody | 0.072 s | 0.081 s (1.14×) | 0.047 s (0.66×) | — | 0.048 s (0.67×) |
| nqueens | 1.052 s | 1.021 s (0.97×) | 0.961 s (0.91×) | — | 0.377 s (0.36×) |
| numparse | 0.177 s | 0.272 s (1.53×) | 0.197 s (1.11×) | — | 0.165 s (0.93×) |
| pagerank | 0.088 s | 0.038 s (0.44×) | 0.089 s (1.01×) | — | 0.040 s (0.46×) |
| partitions | 0.061 s | 0.054 s (0.89×) | 0.066 s (1.08×) | — | 0.066 s (1.09×) |
| paths | 0.056 s | 0.054 s (0.96×) | 0.053 s (0.94×) | 0.034 s (0.61×) | 0.053 s (0.95×) |
| pip | 0.290 s | 0.397 s (1.37×) | 0.333 s (1.15×) | — | 0.164 s (0.57×) |
| polyeval | 0.109 s | 0.110 s (1.01×) | 0.109 s (1.00×) | — | 0.040 s (0.37×) |
| prefix_sum | 0.171 s | 0.351 s (2.06×) | 0.167 s (0.98×) | 0.116 s (0.68×) | 0.116 s (0.68×) |
| qoi | 0.020 s | 0.027 s (1.34×) | 0.050 s (2.46×) | 0.019 s (0.96×) | 0.033 s (1.63×) |
| radix | 0.072 s | 0.068 s (0.95×) | 0.146 s (2.04×) | — | 0.134 s (1.86×) |
| randwalk | 0.065 s | 0.064 s (0.99×) | 0.085 s (1.31×) | — | 0.040 s (0.62×) |
| rangemin | 0.238 s | 0.201 s (0.84×) | 0.346 s (1.45×) | — | 0.130 s (0.54×) |
| records | 0.016 s | 0.083 s (5.17×) | 0.064 s (4.00×) | 0.049 s (3.09×) | 0.041 s (2.59×) |
| regex | 0.040 s | 0.049 s (1.22×) | 0.052 s (1.31×) | — | 0.029 s (0.71×) |
| rle | 0.015 s | 0.016 s (1.07×) | 0.047 s (3.23×) | — | 0.051 s (3.47×) |
| roman | 0.056 s | 0.160 s (2.83×) | 0.147 s (2.60×) | — | 0.066 s (1.16×) |
| rotate | 0.136 s | 0.169 s (1.24×) | 0.157 s (1.16×) | — | 0.080 s (0.58×) |
| rule110 | 0.250 s | 0.273 s (1.09×) | 1.461 s (5.84×) | — | 0.782 s (3.12×) |
| sandpile | 0.106 s | 0.606 s (5.69×) | 0.422 s (3.97×) | — | 0.468 s (4.40×) |
| scale | 0.329 s | 0.362 s (1.10×) | 0.149 s (0.45×) | 0.260 s (0.79×) | 0.074 s (0.23×) |
| segments | 0.060 s | 0.063 s (1.04×) | 0.081 s (1.34×) | — | 0.040 s (0.67×) |
| select | 0.610 s | 0.691 s (1.13×) | 0.533 s (0.87×) | — | 0.280 s (0.46×) |
| semver | 0.257 s | 0.268 s (1.04×) | 0.320 s (1.24×) | — | 0.185 s (0.72×) |
| sha1 | 0.013 s | 0.014 s (1.13×) | 0.023 s (1.84×) | — | 0.023 s (1.83×) |
| sha256 | 0.010 s | 0.012 s (1.13×) | 0.017 s (1.69×) | — | 0.017 s (1.60×) |
| shuffle | 0.132 s | 0.131 s (0.99×) | 0.159 s (1.20×) | — | 0.179 s (1.35×) |
| sieve | 0.113 s | 0.130 s (1.14×) | 0.252 s (2.22×) | — | 0.129 s (1.13×) |
| siphash | 0.029 s | 0.029 s (1.00×) | 0.012 s (0.41×) | — | 0.010 s (0.33×) |
| sort | 1.214 s | 0.157 s (0.13×) | 0.094 s (0.08×) | 0.091 s (0.07×) | 0.085 s (0.07×) |
| soundex | 0.173 s | 0.198 s (1.14×) | 0.175 s (1.01×) | — | 0.087 s (0.50×) |
| sudoku | 0.206 s | 0.238 s (1.15×) | 0.458 s (2.22×) | — | 0.324 s (1.57×) |
| sum_of_squares | 0.014 s | 0.022 s (1.60×) | 0.008 s (0.61×) | 0.013 s (0.99×) | 0.007 s (0.53×) |
| template | 0.074 s | 0.142 s (1.93×) | 0.180 s (2.45×) | — | 0.120 s (1.63×) |
| tokenize | 0.053 s | 0.028 s (0.52×) | 0.034 s (0.63×) | — | 0.020 s (0.38×) |
| topo | 0.025 s | 0.044 s (1.72×) | 0.050 s (1.95×) | — | 0.038 s (1.48×) |
| totient | 0.187 s | 0.194 s (1.03×) | 0.212 s (1.13×) | — | 0.206 s (1.10×) |
| traffic | 0.071 s | 0.639 s (8.96×) | 0.270 s (3.78×) | — | 0.165 s (2.31×) |
| translit | 0.015 s | 0.021 s (1.43×) | 0.038 s (2.62×) | — | 0.037 s (2.53×) |
| tree | 0.804 s | 0.944 s (1.17×) | 0.218 s (0.27×) | 0.590 s (0.73×) | 0.123 s (0.15×) |
| trie | 0.023 s | 0.043 s (1.91×) | 0.060 s (2.65×) | — | 0.042 s (1.85×) |
| tsp | 0.179 s | 0.231 s (1.29×) | 0.349 s (1.95×) | — | 0.161 s (0.90×) |
| ui | — | — | 0.059 s | — | 0.044 s |
| url | 0.165 s | 0.072 s (0.43×) | 0.187 s (1.13×) | — | 0.094 s (0.57×) |
| utf8 | 0.051 s | 0.057 s (1.11×) | 0.069 s (1.34×) | — | 0.027 s (0.53×) |
| varint | 0.032 s | 0.039 s (1.23×) | 0.067 s (2.13×) | — | 0.064 s (2.02×) |
| vm | 0.011 s | 0.014 s (1.28×) | 0.018 s (1.56×) | — | 0.018 s (1.58×) |
| wordfreq | 0.092 s | 0.043 s (0.47×) | 0.117 s (1.28×) | — | 0.112 s (1.23×) |
| wordwrap | 0.051 s | 0.175 s (3.43×) | 0.141 s (2.75×) | — | 0.124 s (2.43×) |
| xmltags | 0.060 s | 0.038 s (0.63×) | 0.170 s (2.84×) | — | 0.108 s (1.80×) |
| xxhash32 | 0.006 s | 0.006 s (1.05×) | 0.016 s (2.74×) | — | 0.016 s (2.80×) |
| xxhash64 | 0.006 s | 0.006 s (1.08×) | 0.007 s (1.23×) | — | 0.008 s (1.41×) |
| zalgo | 0.016 s | 0.021 s (1.31×) | 0.022 s (1.39×) | — | 0.022 s (1.38×) |

How this was measured: 2026-12-27 14:01 UTC, a GitHub-hosted runner (shared), AMD64 Family 26 Model 2 Stepping 1, AuthenticAMD, 4 cores, Windows 2025Server (10.0.26100); commit 08269f119691, mimic 0.4.7 (08269f119, LLVM 23.1.4); C: clang version 23.1.4, -O3 -march=native; Rust: rustc 1.101.0 (4fe83d837 2026-12-22), -C opt-level=3 -C target-cpu=native; best of 5 runs after a warm-up; Python 3.12.10 for the runner.

### The whole corpus on CI machines (0.4.6, 2026-12-26)

All benchmarks of the corpus on GitHub's CI machines, run [51877312458](https://github.com/mimiccodes/mimic/actions/runs/51877312458): best of 5 runs after a warm-up; each ratio is to C (below 1.0 is faster than C). C and Rust run their sequential versions on one core; Rust + Rayon is the parallel Rust version, where there is one.

Against 0.4.5 (the same kind of machines, [phase pages](https://github.com/mimiccodes/mimic/tree/bench/phases/0.4.5)), Mimic's ratio to C, geometric mean over every benchmark measured in both:

| System | 0.4.5, 1 core | 0.4.6, 1 core | 0.4.5, all cores | 0.4.6, all cores |
|---|---|---|---|---|
| Linux x86-64 | 1.24× | 1.19× | 0.83× | 0.78× |
| macOS arm64 | 1.31× | 1.29× | 0.90× | 0.86× |
| Windows x86-64 | 1.29× | 1.24× | 0.91× | 0.86× |

Faster on one core on all three systems by more than 10%: `fft` 2.85×, `wordwrap` 1.16×, `numparse` 1.20×, `csv` 1.11×, `template` 1.10×. Slower on all three by more than 10%: none. Three benchmarks are new in 0.4.6 (`backprop`, `fft_map`, `lu`) and are not in the comparison. The Linux machine of this run is an AMD EPYC 7763, where 0.4.5's was an EPYC 9V74, so the Linux comparison is across two kinds of processor (macOS and Windows have the same processor as before).

The held-out set on 0.4.6, on a dedicated AWS c7a.4xlarge (nightly built from 112e412; at least 10 rounds a program; run [51829794493](https://github.com/mimiccodes/mimic/actions/runs/51829794493)): Mimic on one core against C, geometric mean 1.27× (1.26× taking each program's median over its rounds; 1.21× against the system's C compiler, gcc 13.3, -O3 -march=native). The slowest: `polynomial` 2.44×, `brackets` 2.08×, `bfsgrid` 1.99×, `mergesort` 1.94×, `caesar` 1.93×. The stage's goal (at most 1.5×, no program above 3×) is met.

**Linux x86-64** (AMD EPYC 7763 64-Core Processor, Linux 7.0.0-1020-azure, 4 cores, load average 1.3 at the end)

| Benchmark | C | Rust | Mimic, 1 core | Rust + Rayon, all cores | Mimic, all cores |
|---|---|---|---|---|---|
| adler32 | 0.033 s | 0.034 s (1.03×) | 0.046 s (1.38×) | — | 0.046 s (1.37×) |
| aho | 0.026 s | 0.026 s (0.98×) | 0.078 s (3.01×) | — | 0.072 s (2.76×) |
| anagram | 0.073 s | 0.062 s (0.85×) | 0.080 s (1.09×) | — | 0.062 s (0.85×) |
| backprop | 0.315 s | — | 0.284 s (0.90×) | — | 0.230 s (0.73×) |
| base32 | 0.017 s | 0.035 s (2.00×) | 0.028 s (1.59×) | — | 0.015 s (0.88×) |
| base64 | 0.020 s | 0.022 s (1.09×) | 0.049 s (2.47×) | — | 0.031 s (1.56×) |
| bellman | 0.020 s | 0.024 s (1.20×) | 0.080 s (4.06×) | — | 0.038 s (1.94×) |
| bfs | 0.024 s | 0.037 s (1.55×) | 0.044 s (1.83×) | — | 0.033 s (1.36×) |
| bigfact | 0.203 s | 0.197 s (0.97×) | 0.179 s (0.88×) | — | 0.179 s (0.88×) |
| bigmul | 0.222 s | 0.220 s (0.99×) | 0.243 s (1.10×) | — | 0.126 s (0.57×) |
| bipartite | 0.017 s | 0.040 s (2.30×) | 0.037 s (2.12×) | — | 0.027 s (1.52×) |
| bitpack | 0.057 s | 0.057 s (1.00×) | 0.043 s (0.76×) | — | 0.027 s (0.48×) |
| bitset | 0.044 s | 0.044 s (0.98×) | 0.040 s (0.89×) | — | 0.021 s (0.48×) |
| blackscholes | 1.438 s | 0.950 s (0.66×) | 1.505 s (1.05×) | — | 0.542 s (0.38×) |
| bloom | 0.040 s | 0.041 s (1.02×) | 0.061 s (1.55×) | — | 0.053 s (1.35×) |
| brainf | 0.027 s | 0.036 s (1.32×) | 0.034 s (1.26×) | — | 0.034 s (1.26×) |
| bsearch | 0.798 s | 0.654 s (0.82×) | 0.373 s (0.47×) | — | 0.170 s (0.21×) |
| bwt | 0.167 s | 0.056 s (0.34×) | 0.135 s (0.81×) | — | 0.052 s (0.31×) |
| catalan | 0.289 s | 0.272 s (0.94×) | 0.163 s (0.56×) | — | 0.177 s (0.61×) |
| chacha20 | 0.022 s | 0.027 s (1.20×) | 0.037 s (1.65×) | — | 0.023 s (1.05×) |
| coins | 0.183 s | 0.183 s (1.00×) | 0.162 s (0.89×) | — | 0.163 s (0.89×) |
| collatz | 0.428 s | 0.434 s (1.01×) | 0.848 s (1.98×) | — | 0.328 s (0.77×) |
| components | 0.018 s | 0.020 s (1.10×) | 0.021 s (1.17×) | — | 0.020 s (1.12×) |
| coprime | 0.424 s | 0.424 s (1.00×) | 0.428 s (1.01×) | — | 0.146 s (0.34×) |
| crc32 | 0.027 s | 0.027 s (0.99×) | 0.029 s (1.06×) | — | 0.028 s (1.02×) |
| crc64 | 0.027 s | 0.027 s (1.01×) | 0.025 s (0.93×) | — | 0.025 s (0.91×) |
| csv | 0.079 s | 0.065 s (0.83×) | 0.142 s (1.80×) | — | 0.087 s (1.10×) |
| dct | 0.152 s | 0.236 s (1.55×) | 0.389 s (2.57×) | — | 0.193 s (1.27×) |
| diff | 0.056 s | 0.066 s (1.17×) | 0.103 s (1.83×) | — | 0.051 s (0.91×) |
| dither | 0.176 s | 0.122 s (0.69×) | 0.286 s (1.63×) | — | 0.093 s (0.53×) |
| expr | 0.150 s | 0.098 s (0.66×) | 0.199 s (1.33×) | — | 0.089 s (0.60×) |
| fenwick | 0.074 s | 0.077 s (1.04×) | 0.087 s (1.17×) | — | 0.059 s (0.79×) |
| fft | 0.237 s | 0.241 s (1.02×) | 0.160 s (0.68×) | — | 0.119 s (0.50×) |
| fft_map | 0.238 s | 0.241 s (1.01×) | 1.053 s (4.41×) | — | 0.426 s (1.78×) |
| fib | 0.113 s | 0.120 s (1.07×) | 0.101 s (0.89×) | 0.046 s (0.40×) | 0.046 s (0.41×) |
| fibmod | 0.335 s | 0.337 s (1.01×) | 0.262 s (0.78×) | — | 0.074 s (0.22×) |
| filters | 0.298 s | 0.281 s (0.94×) | 0.184 s (0.62×) | 0.154 s (0.52×) | 0.087 s (0.29×) |
| filters_stencil | 0.298 s | 0.281 s (0.94×) | 0.173 s (0.58×) | — | 0.076 s (0.25×) |
| flood | 0.117 s | 0.120 s (1.03×) | 0.117 s (1.01×) | — | 0.113 s (0.97×) |
| floyd | 0.248 s | 0.169 s (0.68×) | 0.132 s (0.53×) | — | 0.086 s (0.35×) |
| fnv1a | 0.017 s | 0.017 s (0.99×) | 0.018 s (1.09×) | — | 0.017 s (1.01×) |
| gauss | 0.365 s | 0.351 s (0.96×) | 0.187 s (0.51×) | — | 0.107 s (0.29×) |
| gridcheck | 0.269 s | 0.212 s (0.79×) | 0.148 s (0.55×) | — | 0.147 s (0.55×) |
| hashmap | 0.091 s | 0.092 s (1.00×) | 0.090 s (0.99×) | — | 0.063 s (0.69×) |
| heap | 0.122 s | 0.140 s (1.14×) | 0.141 s (1.15×) | — | 0.139 s (1.13×) |
| heat | 0.313 s | 0.510 s (1.63×) | 0.998 s (3.19×) | — | 0.524 s (1.67×) |
| histeq | 0.085 s | 0.088 s (1.03×) | 0.121 s (1.42×) | — | 0.068 s (0.80×) |
| http | 0.367 s | 0.672 s (1.83×) | 0.525 s (1.43×) | — | 0.441 s (1.20×) |
| http_echo | 0.563 s | 1.014 s (1.80×) | 0.647 s (1.15×) | — | 0.619 s (1.10×) |
| http_parse | 0.071 s | 0.063 s (0.88×) | 0.125 s (1.76×) | — | 0.105 s (1.48×) |
| http_route | 0.534 s | 0.864 s (1.62×) | 0.734 s (1.38×) | — | 0.613 s (1.15×) |
| huffman | 0.004 s | 0.005 s (1.09×) | 0.011 s (2.55×) | — | 0.013 s (3.00×) |
| hull | 0.473 s | 0.135 s (0.29×) | 0.138 s (0.29×) | — | 0.114 s (0.24×) |
| ini | 0.068 s | 0.092 s (1.35×) | 0.222 s (3.27×) | — | 0.150 s (2.21×) |
| integral | 0.329 s | 0.328 s (1.00×) | 0.363 s (1.10×) | — | 0.129 s (0.39×) |
| intervals | 0.313 s | 0.112 s (0.36×) | 0.050 s (0.16×) | — | 0.031 s (0.10×) |
| ising | 0.185 s | 0.175 s (0.94×) | 0.155 s (0.84×) | — | 0.082 s (0.45×) |
| json | 0.323 s | 0.254 s (0.79×) | 0.200 s (0.62×) | — | 0.187 s (0.58×) |
| kmeans | 0.745 s | 0.475 s (0.64×) | 0.725 s (0.97×) | — | 0.378 s (0.51×) |
| kmp | 0.096 s | 0.049 s (0.51×) | 0.097 s (1.01×) | — | 0.081 s (0.84×) |
| knapsack | 0.126 s | 0.126 s (1.00×) | 0.059 s (0.47×) | — | 0.078 s (0.62×) |
| knight | 0.441 s | 0.675 s (1.53×) | 0.904 s (2.05×) | — | 0.439 s (0.99×) |
| langton | 0.146 s | 0.144 s (0.98×) | 0.208 s (1.42×) | — | 0.207 s (1.42×) |
| lcs | 0.550 s | 0.532 s (0.97×) | 0.396 s (0.72×) | — | 0.397 s (0.72×) |
| levenshtein | 0.131 s | 0.064 s (0.49×) | 0.135 s (1.03×) | — | 0.065 s (0.50×) |
| life | 0.599 s | 0.867 s (1.45×) | 1.744 s (2.91×) | — | 0.696 s (1.16×) |
| lis | 0.237 s | 0.213 s (0.90×) | 0.110 s (0.46×) | — | 0.110 s (0.46×) |
| lisp | 0.167 s | 0.130 s (0.78×) | 0.194 s (1.16×) | — | 0.104 s (0.62×) |
| lru | 0.032 s | 0.037 s (1.14×) | 0.041 s (1.28×) | — | 0.041 s (1.28×) |
| lu | 0.084 s | 0.083 s (0.99×) | 0.055 s (0.66×) | — | 0.042 s (0.50×) |
| lz77 | 0.003 s | 0.003 s (1.22×) | 0.009 s (3.17×) | — | 0.009 s (3.22×) |
| lzw | 0.060 s | 0.063 s (1.04×) | 0.069 s (1.15×) | — | 0.057 s (0.94×) |
| manacher | 0.049 s | 0.051 s (1.04×) | 0.038 s (0.78×) | — | 0.036 s (0.74×) |
| mandelbrot | 0.577 s | 0.654 s (1.13×) | 0.429 s (0.74×) | 0.180 s (0.31×) | 0.184 s (0.32×) |
| mapcount | 0.049 s | 0.077 s (1.57×) | 0.075 s (1.53×) | — | 0.076 s (1.54×) |
| markdown | 0.115 s | 0.185 s (1.60×) | 0.384 s (3.33×) | — | 0.200 s (1.73×) |
| matchain | 0.030 s | 0.029 s (0.97×) | 0.067 s (2.27×) | — | 0.048 s (1.62×) |
| matmul | 0.196 s | 0.197 s (1.01×) | 0.057 s (0.29×) | 0.529 s (2.70×) | 0.033 s (0.17×) |
| maze | 0.014 s | 0.021 s (1.48×) | 0.019 s (1.36×) | — | 0.018 s (1.28×) |
| md5 | 0.027 s | 0.027 s (0.99×) | 0.032 s (1.17×) | — | 0.029 s (1.07×) |
| millerrabin | 0.581 s | 0.671 s (1.15×) | 0.974 s (1.68×) | — | 0.284 s (0.49×) |
| montecarlo | 0.568 s | 0.585 s (1.03×) | 0.569 s (1.00×) | — | 0.238 s (0.42×) |
| mst | 0.184 s | 0.066 s (0.36×) | 0.066 s (0.36×) | — | 0.058 s (0.31×) |
| murmur3 | 0.009 s | 0.009 s (1.02×) | 0.012 s (1.36×) | — | 0.011 s (1.29×) |
| nbody | 0.100 s | 0.111 s (1.11×) | 0.064 s (0.65×) | — | 0.064 s (0.65×) |
| nqueens | 1.135 s | 1.145 s (1.01×) | 1.315 s (1.16×) | — | 0.434 s (0.38×) |
| numparse | 0.215 s | 0.307 s (1.43×) | 0.240 s (1.11×) | — | 0.174 s (0.81×) |
| pagerank | 0.112 s | 0.055 s (0.49×) | 0.115 s (1.03×) | — | 0.049 s (0.43×) |
| partitions | 0.111 s | 0.097 s (0.87×) | 0.098 s (0.88×) | — | 0.098 s (0.88×) |
| paths | 0.052 s | 0.059 s (1.14×) | 0.059 s (1.13×) | 0.037 s (0.72×) | 0.059 s (1.14×) |
| pip | 0.378 s | 0.324 s (0.86×) | 0.569 s (1.51×) | — | 0.272 s (0.72×) |
| polyeval | 0.141 s | 0.143 s (1.01×) | 0.144 s (1.02×) | — | 0.056 s (0.40×) |
| prefix_sum | 0.431 s | 0.474 s (1.10×) | 0.107 s (0.25×) | 0.250 s (0.58×) | 0.095 s (0.22×) |
| qoi | 0.027 s | 0.036 s (1.37×) | 0.063 s (2.36×) | 0.027 s (1.02×) | 0.053 s (2.00×) |
| radix | 0.132 s | 0.136 s (1.03×) | 0.183 s (1.38×) | — | 0.163 s (1.23×) |
| randwalk | 0.230 s | 0.230 s (1.00×) | 0.411 s (1.79×) | — | 0.181 s (0.79×) |
| rangemin | 0.274 s | 0.328 s (1.20×) | 0.309 s (1.13×) | — | 0.178 s (0.65×) |
| records | 0.025 s | 0.081 s (3.22×) | 0.036 s (1.43×) | 0.056 s (2.23×) | 0.021 s (0.85×) |
| regex | 0.053 s | 0.064 s (1.22×) | 0.061 s (1.15×) | — | 0.033 s (0.63×) |
| rle | 0.024 s | 0.025 s (1.04×) | 0.057 s (2.38×) | — | 0.053 s (2.21×) |
| roman | 0.072 s | 0.166 s (2.30×) | 0.177 s (2.45×) | — | 0.081 s (1.13×) |
| rotate | 0.269 s | 0.362 s (1.35×) | 0.294 s (1.09×) | — | 0.153 s (0.57×) |
| rule110 | 0.360 s | 0.590 s (1.64×) | 1.871 s (5.19×) | — | 0.990 s (2.75×) |
| sandpile | 0.284 s | 0.765 s (2.69×) | 0.709 s (2.50×) | — | 0.710 s (2.50×) |
| scale | 0.211 s | 0.492 s (2.33×) | 0.278 s (1.32×) | 0.341 s (1.61×) | 0.137 s (0.65×) |
| segments | 0.165 s | 0.156 s (0.95×) | 0.136 s (0.82×) | — | 0.068 s (0.41×) |
| select | 0.887 s | 1.227 s (1.38×) | 0.648 s (0.73×) | — | 0.310 s (0.35×) |
| semver | 0.316 s | 0.340 s (1.08×) | 0.410 s (1.30×) | — | 0.215 s (0.68×) |
| sha1 | 0.013 s | 0.014 s (1.10×) | 0.027 s (2.09×) | — | 0.026 s (1.99×) |
| sha256 | 0.010 s | 0.010 s (1.05×) | 0.018 s (1.85×) | — | 0.019 s (1.94×) |
| shuffle | 0.147 s | 0.146 s (1.00×) | 0.127 s (0.87×) | — | 0.126 s (0.86×) |
| sieve | 0.165 s | 0.190 s (1.15×) | 0.462 s (2.80×) | — | 0.216 s (1.30×) |
| siphash | 0.037 s | 0.037 s (1.00×) | 0.022 s (0.61×) | — | 0.010 s (0.28×) |
| sort | 0.894 s | 0.229 s (0.26×) | 0.134 s (0.15×) | 0.140 s (0.16×) | 0.075 s (0.08×) |
| soundex | 0.246 s | 0.172 s (0.70×) | 0.266 s (1.08×) | — | 0.133 s (0.54×) |
| sudoku | 0.245 s | 0.299 s (1.22×) | 0.703 s (2.87×) | — | 0.476 s (1.94×) |
| sum_of_squares | 0.031 s | 0.059 s (1.91×) | 0.014 s (0.45×) | 0.076 s (2.46×) | 0.007 s (0.24×) |
| template | 0.109 s | 0.164 s (1.51×) | 0.245 s (2.26×) | — | 0.149 s (1.37×) |
| tokenize | 0.039 s | 0.032 s (0.82×) | 0.040 s (1.01×) | — | 0.022 s (0.56×) |
| topo | 0.028 s | 0.033 s (1.18×) | 0.067 s (2.38×) | — | 0.044 s (1.59×) |
| totient | 0.191 s | 0.198 s (1.03×) | 0.167 s (0.87×) | — | 0.159 s (0.83×) |
| traffic | 0.444 s | 0.900 s (2.03×) | 0.456 s (1.03×) | — | 0.258 s (0.58×) |
| translit | 0.025 s | 0.042 s (1.73×) | 0.070 s (2.86×) | — | 0.068 s (2.76×) |
| tree | 0.532 s | 0.624 s (1.17×) | 0.180 s (0.34×) | 0.442 s (0.83×) | 0.087 s (0.16×) |
| trie | 0.043 s | 0.035 s (0.81×) | 0.044 s (1.04×) | — | 0.033 s (0.76×) |
| tsp | 0.227 s | 0.298 s (1.31×) | 0.521 s (2.29×) | — | 0.228 s (1.00×) |
| ui | — | — | 0.063 s | — | 0.049 s |
| url | 0.096 s | 0.105 s (1.10×) | 0.267 s (2.78×) | — | 0.127 s (1.33×) |
| utf8 | 0.057 s | 0.068 s (1.19×) | 0.086 s (1.51×) | — | 0.031 s (0.55×) |
| varint | 0.070 s | 0.088 s (1.27×) | 0.121 s (1.73×) | — | 0.112 s (1.61×) |
| vm | 0.016 s | 0.022 s (1.34×) | 0.027 s (1.68×) | — | 0.027 s (1.68×) |
| wordfreq | 0.152 s | 0.057 s (0.37×) | 0.163 s (1.07×) | — | 0.124 s (0.81×) |
| wordwrap | 0.053 s | 0.202 s (3.85×) | 0.157 s (2.99×) | — | 0.141 s (2.68×) |
| xmltags | 0.070 s | 0.054 s (0.77×) | 0.192 s (2.73×) | — | 0.127 s (1.81×) |
| xxhash32 | 0.007 s | 0.007 s (0.98×) | 0.012 s (1.60×) | — | 0.011 s (1.48×) |
| xxhash64 | 0.007 s | 0.007 s (1.05×) | 0.007 s (0.99×) | — | 0.006 s (0.92×) |
| zalgo | 0.032 s | 0.039 s (1.19×) | 0.031 s (0.96×) | — | 0.024 s (0.73×) |

How this was measured: 2026-12-26 01:48 UTC, a GitHub-hosted runner (shared), AMD EPYC 7763 64-Core Processor, 4 cores, 15.6 GB of memory, Linux 7.0.0-1020-azure (#21~24.04.2-Ubuntu SMP PREEMPT Tue Nov 10 01:36:36 UTC 2026); commit 461f6f42ebd4, mimic 0.4.6 (461f6f42e, LLVM 23.1.4); C: clang version 23.1.4, -O3 -march=native; Rust: rustc 1.101.0 (4fe83d837 2026-12-22), -C opt-level=3 -C target-cpu=native; best of 5 runs after a warm-up; Python 3.12.3 for the runner.

**macOS arm64** (Apple M1 (Virtual), Darwin 24.6.0, 3 cores, load average 2.1 at the end)

| Benchmark | C | Rust | Mimic, 1 core | Rust + Rayon, all cores | Mimic, all cores |
|---|---|---|---|---|---|
| adler32 | 0.030 s | 0.030 s (1.01×) | 0.048 s (1.61×) | — | 0.045 s (1.51×) |
| aho | 0.022 s | 0.021 s (0.97×) | 0.058 s (2.65×) | — | 0.065 s (2.95×) |
| anagram | 0.039 s | 0.052 s (1.34×) | 0.063 s (1.61×) | — | 0.048 s (1.24×) |
| backprop | 0.442 s | — | 0.215 s (0.49×) | — | 0.195 s (0.44×) |
| base32 | 0.025 s | 0.021 s (0.85×) | 0.023 s (0.93×) | — | 0.014 s (0.56×) |
| base64 | 0.013 s | 0.013 s (1.01×) | 0.043 s (3.39×) | — | 0.025 s (1.92×) |
| bellman | 0.016 s | 0.019 s (1.20×) | 0.052 s (3.26×) | — | 0.042 s (2.67×) |
| bfs | 0.022 s | 0.025 s (1.17×) | 0.038 s (1.75×) | — | 0.030 s (1.39×) |
| bigfact | 0.290 s | 0.305 s (1.05×) | 0.508 s (1.75×) | — | 0.511 s (1.76×) |
| bigmul | 0.360 s | 0.338 s (0.94×) | 0.335 s (0.93×) | — | 0.134 s (0.37×) |
| bipartite | 0.017 s | 0.053 s (3.06×) | 0.037 s (2.10×) | — | 0.029 s (1.67×) |
| bitpack | 0.030 s | 0.030 s (1.01×) | 0.061 s (2.02×) | — | 0.042 s (1.41×) |
| bitset | 0.046 s | 0.048 s (1.04×) | 0.047 s (1.01×) | — | 0.025 s (0.55×) |
| blackscholes | 0.721 s | 0.721 s (1.00×) | 0.883 s (1.22×) | — | 0.280 s (0.39×) |
| bloom | 0.042 s | 0.038 s (0.90×) | 0.082 s (1.95×) | — | 0.069 s (1.63×) |
| brainf | 0.020 s | 0.025 s (1.22×) | 0.029 s (1.41×) | — | 0.031 s (1.54×) |
| bsearch | 0.558 s | 0.445 s (0.80×) | 0.533 s (0.95×) | — | 0.249 s (0.45×) |
| bwt | 0.175 s | 0.051 s (0.29×) | 0.121 s (0.69×) | — | 0.055 s (0.31×) |
| catalan | 0.194 s | 0.217 s (1.12×) | 0.151 s (0.78×) | — | 0.171 s (0.88×) |
| chacha20 | 0.024 s | 0.026 s (1.10×) | 0.043 s (1.81×) | — | 0.018 s (0.75×) |
| coins | 0.133 s | 0.152 s (1.14×) | 0.144 s (1.09×) | — | 0.153 s (1.15×) |
| collatz | 0.482 s | 0.486 s (1.01×) | 0.485 s (1.01×) | — | 0.175 s (0.36×) |
| components | 0.018 s | 0.018 s (1.01×) | 0.024 s (1.33×) | — | 0.021 s (1.19×) |
| coprime | 0.402 s | 0.381 s (0.95×) | 0.439 s (1.09×) | — | 0.160 s (0.40×) |
| crc32 | 0.032 s | 0.031 s (0.98×) | 0.036 s (1.12×) | — | 0.036 s (1.13×) |
| crc64 | 0.029 s | 0.031 s (1.09×) | 0.030 s (1.05×) | — | 0.029 s (1.01×) |
| csv | 0.081 s | 0.059 s (0.73×) | 0.141 s (1.75×) | — | 0.073 s (0.91×) |
| dct | 0.153 s | 0.184 s (1.20×) | 0.279 s (1.82×) | — | 0.136 s (0.89×) |
| diff | 0.046 s | 0.061 s (1.32×) | 0.085 s (1.86×) | — | 0.033 s (0.72×) |
| dither | 0.152 s | 0.150 s (0.98×) | 0.267 s (1.75×) | — | 0.089 s (0.59×) |
| expr | 0.092 s | 0.092 s (1.00×) | 0.175 s (1.90×) | — | 0.075 s (0.82×) |
| fenwick | 0.078 s | 0.075 s (0.96×) | 0.097 s (1.24×) | — | 0.065 s (0.84×) |
| fft | 0.170 s | 0.175 s (1.03×) | 0.139 s (0.82×) | — | 0.103 s (0.61×) |
| fft_map | 0.171 s | 0.193 s (1.13×) | 0.528 s (3.09×) | — | 0.300 s (1.76×) |
| fib | 0.136 s | 0.147 s (1.08×) | 0.149 s (1.10×) | 0.053 s (0.39×) | 0.060 s (0.45×) |
| fibmod | 0.305 s | 0.305 s (1.00×) | 0.246 s (0.80×) | — | 0.097 s (0.32×) |
| filters | 0.202 s | 0.195 s (0.96×) | 0.141 s (0.70×) | 0.106 s (0.53×) | 0.050 s (0.25×) |
| filters_stencil | 0.197 s | 0.218 s (1.11×) | 0.119 s (0.60×) | — | 0.050 s (0.25×) |
| flood | 0.079 s | 0.090 s (1.13×) | 0.094 s (1.19×) | — | 0.102 s (1.28×) |
| floyd | 0.330 s | 0.145 s (0.44×) | 0.119 s (0.36×) | — | 0.070 s (0.21×) |
| fnv1a | 0.017 s | 0.017 s (1.01×) | 0.022 s (1.30×) | — | 0.019 s (1.14×) |
| gauss | 0.198 s | 0.196 s (0.99×) | 0.217 s (1.10×) | — | 0.118 s (0.60×) |
| gridcheck | 0.118 s | 0.105 s (0.90×) | 0.092 s (0.78×) | — | 0.090 s (0.76×) |
| hashmap | 0.057 s | 0.064 s (1.14×) | 0.085 s (1.50×) | — | 0.064 s (1.14×) |
| heap | 0.125 s | 0.135 s (1.08×) | 0.182 s (1.46×) | — | 0.170 s (1.36×) |
| heat | 0.488 s | 0.541 s (1.11×) | 0.725 s (1.49×) | — | 0.448 s (0.92×) |
| histeq | 0.118 s | 0.114 s (0.97×) | 0.119 s (1.00×) | — | 0.056 s (0.47×) |
| http | 0.397 s | 0.587 s (1.48×) | 0.578 s (1.46×) | — | 0.595 s (1.50×) |
| http_echo | 0.705 s | 0.954 s (1.35×) | 0.949 s (1.35×) | — | 0.901 s (1.28×) |
| http_parse | 0.092 s | 0.057 s (0.62×) | 0.145 s (1.58×) | — | 0.127 s (1.38×) |
| http_route | 0.656 s | 0.848 s (1.29×) | 0.844 s (1.29×) | — | 0.883 s (1.35×) |
| huffman | 0.007 s | 0.006 s (0.81×) | 0.011 s (1.53×) | — | 0.013 s (1.85×) |
| hull | 0.270 s | 0.103 s (0.38×) | 0.119 s (0.44×) | — | 0.103 s (0.38×) |
| ini | 0.088 s | 0.088 s (1.00×) | 0.240 s (2.73×) | — | 0.157 s (1.78×) |
| integral | 0.240 s | 0.231 s (0.97×) | 0.299 s (1.25×) | — | 0.180 s (0.75×) |
| intervals | 0.230 s | 0.079 s (0.34×) | 0.047 s (0.21×) | — | 0.038 s (0.17×) |
| ising | 0.179 s | 0.176 s (0.98×) | 0.100 s (0.55×) | — | 0.065 s (0.36×) |
| json | 0.261 s | 0.169 s (0.65×) | 0.196 s (0.75×) | — | 0.187 s (0.72×) |
| kmeans | 0.728 s | 0.527 s (0.72×) | 0.762 s (1.05×) | — | 0.537 s (0.74×) |
| kmp | 0.099 s | 0.097 s (0.97×) | 0.128 s (1.29×) | — | 0.101 s (1.02×) |
| knapsack | 0.097 s | 0.104 s (1.07×) | 0.109 s (1.12×) | — | 0.136 s (1.41×) |
| knight | 0.353 s | 0.597 s (1.69×) | 0.949 s (2.69×) | — | 0.345 s (0.98×) |
| langton | 0.147 s | 0.141 s (0.96×) | 0.291 s (1.98×) | — | 0.301 s (2.05×) |
| lcs | 0.955 s | 0.913 s (0.96×) | 0.396 s (0.41×) | — | 0.395 s (0.41×) |
| levenshtein | 0.065 s | 0.068 s (1.04×) | 0.177 s (2.71×) | — | 0.071 s (1.09×) |
| life | 0.591 s | 0.951 s (1.61×) | 1.488 s (2.52×) | — | 0.715 s (1.21×) |
| lis | 0.202 s | 0.104 s (0.51×) | 0.119 s (0.59×) | — | 0.119 s (0.59×) |
| lisp | 0.136 s | 0.109 s (0.80×) | 0.197 s (1.45×) | — | 0.085 s (0.62×) |
| lru | 0.028 s | 0.033 s (1.19×) | 0.037 s (1.32×) | — | 0.038 s (1.35×) |
| lu | 0.109 s | 0.112 s (1.03×) | 0.053 s (0.49×) | — | 0.033 s (0.31×) |
| lz77 | 0.005 s | 0.004 s (0.87×) | 0.008 s (1.65×) | — | 0.009 s (1.89×) |
| lzw | 0.050 s | 0.057 s (1.14×) | 0.063 s (1.26×) | — | 0.051 s (1.02×) |
| manacher | 0.036 s | 0.039 s (1.08×) | 0.034 s (0.94×) | — | 0.033 s (0.91×) |
| mandelbrot | 0.716 s | 0.717 s (1.00×) | 0.443 s (0.62×) | 0.281 s (0.39×) | 0.159 s (0.22×) |
| mapcount | 0.037 s | 0.077 s (2.10×) | 0.070 s (1.89×) | — | 0.083 s (2.24×) |
| markdown | 0.132 s | 0.178 s (1.35×) | 0.409 s (3.11×) | — | 0.204 s (1.55×) |
| matchain | 0.022 s | 0.024 s (1.06×) | 0.055 s (2.46×) | — | 0.059 s (2.64×) |
| matmul | 0.217 s | 0.224 s (1.03×) | 0.042 s (0.19×) | 0.364 s (1.67×) | 0.043 s (0.20×) |
| maze | 0.013 s | 0.022 s (1.68×) | 0.019 s (1.45×) | — | 0.020 s (1.48×) |
| md5 | 0.039 s | 0.035 s (0.89×) | 0.033 s (0.85×) | — | 0.031 s (0.80×) |
| millerrabin | 0.516 s | 0.540 s (1.05×) | 1.355 s (2.63×) | — | 0.529 s (1.03×) |
| montecarlo | 0.333 s | 0.257 s (0.77×) | 0.348 s (1.04×) | — | 0.145 s (0.43×) |
| mst | 0.142 s | 0.054 s (0.38×) | 0.064 s (0.45×) | — | 0.056 s (0.39×) |
| murmur3 | 0.011 s | 0.011 s (1.03×) | 0.018 s (1.71×) | — | 0.017 s (1.64×) |
| nbody | 0.048 s | 0.060 s (1.26×) | 0.047 s (0.98×) | — | 0.045 s (0.94×) |
| nqueens | 1.152 s | 1.123 s (0.98×) | 1.160 s (1.01×) | — | 0.442 s (0.38×) |
| numparse | 0.204 s | 0.240 s (1.17×) | 0.251 s (1.23×) | — | 0.195 s (0.96×) |
| pagerank | 0.083 s | 0.044 s (0.54×) | 0.085 s (1.02×) | — | 0.045 s (0.54×) |
| partitions | 0.070 s | 0.067 s (0.96×) | 0.069 s (0.98×) | — | 0.070 s (1.01×) |
| paths | 0.054 s | 0.055 s (1.02×) | 0.063 s (1.17×) | 0.036 s (0.68×) | 0.060 s (1.13×) |
| pip | 0.445 s | 0.576 s (1.29×) | 0.672 s (1.51×) | — | 0.260 s (0.58×) |
| polyeval | 0.117 s | 0.133 s (1.14×) | 0.117 s (1.00×) | — | 0.049 s (0.42×) |
| prefix_sum | 0.147 s | 0.277 s (1.89×) | 0.139 s (0.95×) | 0.114 s (0.78×) | 0.103 s (0.70×) |
| qoi | 0.024 s | 0.029 s (1.20×) | 0.054 s (2.21×) | 0.020 s (0.81×) | 0.035 s (1.43×) |
| radix | 0.080 s | 0.085 s (1.06×) | 0.149 s (1.86×) | — | 0.130 s (1.62×) |
| randwalk | 0.291 s | 0.289 s (0.99×) | 0.221 s (0.76×) | — | 0.087 s (0.30×) |
| rangemin | 0.186 s | 0.203 s (1.09×) | 0.281 s (1.51×) | — | 0.137 s (0.74×) |
| records | 0.016 s | 0.043 s (2.65×) | 0.033 s (2.03×) | 0.039 s (2.38×) | 0.024 s (1.49×) |
| regex | 0.069 s | 0.068 s (0.99×) | 0.083 s (1.20×) | — | 0.038 s (0.55×) |
| rle | 0.022 s | 0.024 s (1.10×) | 0.052 s (2.40×) | — | 0.039 s (1.80×) |
| roman | 0.066 s | 0.128 s (1.93×) | 0.165 s (2.49×) | — | 0.066 s (1.00×) |
| rotate | 0.242 s | 0.425 s (1.76×) | 0.336 s (1.39×) | — | 0.137 s (0.57×) |
| rule110 | 0.457 s | 0.533 s (1.17×) | 0.729 s (1.60×) | — | 0.520 s (1.14×) |
| sandpile | 0.539 s | 0.695 s (1.29×) | 0.626 s (1.16×) | — | 0.628 s (1.17×) |
| scale | 0.192 s | 0.315 s (1.64×) | 0.206 s (1.07×) | 0.189 s (0.98×) | 0.088 s (0.46×) |
| segments | 0.114 s | 0.186 s (1.64×) | 0.110 s (0.96×) | — | 0.052 s (0.46×) |
| select | 0.803 s | 0.902 s (1.12×) | 0.698 s (0.87×) | — | 0.337 s (0.42×) |
| semver | 0.267 s | 0.248 s (0.93×) | 0.445 s (1.66×) | — | 0.236 s (0.88×) |
| sha1 | 0.025 s | 0.024 s (1.00×) | 0.033 s (1.32×) | — | 0.030 s (1.20×) |
| sha256 | 0.017 s | 0.016 s (0.93×) | 0.021 s (1.24×) | — | 0.020 s (1.17×) |
| shuffle | 0.097 s | 0.119 s (1.22×) | 0.153 s (1.57×) | — | 0.169 s (1.74×) |
| sieve | 0.221 s | 0.255 s (1.15×) | 0.712 s (3.22×) | — | 0.294 s (1.33×) |
| siphash | 0.037 s | 0.037 s (1.00×) | 0.054 s (1.47×) | — | 0.028 s (0.75×) |
| sort | 1.133 s | 0.197 s (0.17×) | 0.118 s (0.10×) | 0.160 s (0.14×) | 0.090 s (0.08×) |
| soundex | 0.209 s | 0.175 s (0.84×) | 0.241 s (1.16×) | — | 0.129 s (0.62×) |
| sudoku | 0.300 s | 0.277 s (0.92×) | 0.987 s (3.29×) | — | 0.671 s (2.24×) |
| sum_of_squares | 0.035 s | 0.047 s (1.37×) | 0.022 s (0.63×) | 0.036 s (1.05×) | 0.013 s (0.36×) |
| template | 0.114 s | 0.181 s (1.59×) | 0.270 s (2.36×) | — | 0.151 s (1.32×) |
| tokenize | 0.042 s | 0.037 s (0.89×) | 0.046 s (1.10×) | — | 0.025 s (0.59×) |
| topo | 0.026 s | 0.054 s (2.08×) | 0.062 s (2.42×) | — | 0.050 s (1.93×) |
| totient | 0.169 s | 0.172 s (1.01×) | 0.211 s (1.24×) | — | 0.219 s (1.29×) |
| traffic | 0.292 s | 0.310 s (1.06×) | 0.313 s (1.07×) | — | 0.198 s (0.68×) |
| translit | 0.027 s | 0.032 s (1.17×) | 0.047 s (1.72×) | — | 0.047 s (1.74×) |
| tree | 0.346 s | 0.369 s (1.07×) | 0.195 s (0.56×) | 0.215 s (0.62×) | 0.070 s (0.20×) |
| trie | 0.027 s | 0.033 s (1.25×) | 0.056 s (2.10×) | — | 0.033 s (1.23×) |
| tsp | 0.156 s | 0.292 s (1.88×) | 0.458 s (2.95×) | — | 0.190 s (1.22×) |
| ui | — | — | 0.093 s | — | 0.058 s |
| url | 0.105 s | 0.089 s (0.84×) | 0.267 s (2.53×) | — | 0.097 s (0.92×) |
| utf8 | 0.052 s | 0.061 s (1.18×) | 0.074 s (1.43×) | — | 0.028 s (0.54×) |
| varint | 0.038 s | 0.045 s (1.17×) | 0.078 s (2.02×) | — | 0.071 s (1.85×) |
| vm | 0.015 s | 0.016 s (1.05×) | 0.022 s (1.46×) | — | 0.022 s (1.45×) |
| wordfreq | 0.079 s | 0.046 s (0.57×) | 0.148 s (1.86×) | — | 0.107 s (1.35×) |
| wordwrap | 0.053 s | 0.128 s (2.41×) | 0.153 s (2.88×) | — | 0.125 s (2.36×) |
| xmltags | 0.074 s | 0.050 s (0.67×) | 0.213 s (2.87×) | — | 0.119 s (1.60×) |
| xxhash32 | 0.008 s | 0.008 s (1.05×) | 0.017 s (2.27×) | — | 0.018 s (2.37×) |
| xxhash64 | 0.007 s | 0.007 s (0.94×) | 0.009 s (1.21×) | — | 0.008 s (1.05×) |
| zalgo | 0.022 s | 0.028 s (1.24×) | 0.028 s (1.23×) | — | 0.022 s (0.99×) |

How this was measured: 2026-12-26 01:50 UTC, a GitHub-hosted runner (shared), Apple M1 (Virtual), 3 cores, 7.0 GB of memory, Darwin 24.6.0 (Darwin Kernel Version 24.6.0: Sun Oct 11 23:44:11 PDT 2026; root:xnu-11417.140.6); commit 461f6f42ebd4, mimic 0.4.6 (461f6f42e, LLVM 23.1.4); C: clang version 23.1.4, -O3 -mcpu=native; Rust: rustc 1.101.0 (4fe83d837 2026-12-22), -C opt-level=3 -C target-cpu=native; best of 5 runs after a warm-up; Python 3.15.3 for the runner.

**Windows x86-64** (AMD64 Family 25 Model 1 Stepping 1, AuthenticAMD, Windows 2025Server, 4 cores, load average 0.0 at the end)

| Benchmark | C | Rust | Mimic, 1 core | Rust + Rayon, all cores | Mimic, all cores |
|---|---|---|---|---|---|
| adler32 | 0.035 s | 0.035 s (1.00×) | 0.058 s (1.64×) | — | 0.060 s (1.71×) |
| aho | 0.034 s | 0.036 s (1.05×) | 0.076 s (2.22×) | — | 0.122 s (3.56×) |
| anagram | 0.062 s | 0.072 s (1.17×) | 0.091 s (1.48×) | — | 0.069 s (1.12×) |
| backprop | 0.281 s | — | 0.351 s (1.25×) | — | 0.273 s (0.97×) |
| base32 | 0.019 s | 0.037 s (1.98×) | 0.032 s (1.71×) | — | 0.023 s (1.22×) |
| base64 | 0.018 s | 0.021 s (1.17×) | 0.070 s (3.81×) | — | 0.058 s (3.17×) |
| bellman | 0.025 s | 0.025 s (1.00×) | 0.081 s (3.21×) | — | 0.043 s (1.72×) |
| bfs | 0.026 s | 0.035 s (1.36×) | 0.051 s (2.00×) | — | 0.045 s (1.78×) |
| bigfact | 0.203 s | 0.203 s (1.00×) | 0.185 s (0.91×) | — | 0.185 s (0.91×) |
| bigmul | 0.210 s | 0.207 s (0.99×) | 0.246 s (1.17×) | — | 0.132 s (0.63×) |
| bipartite | 0.024 s | 0.051 s (2.09×) | 0.039 s (1.63×) | — | 0.029 s (1.20×) |
| bitpack | 0.037 s | 0.037 s (1.00×) | 0.062 s (1.67×) | — | 0.050 s (1.36×) |
| bitset | 0.045 s | 0.046 s (1.01×) | 0.046 s (1.01×) | — | 0.028 s (0.62×) |
| blackscholes | 1.329 s | 0.968 s (0.73×) | 1.564 s (1.18×) | — | 0.586 s (0.44×) |
| bloom | 0.053 s | 0.055 s (1.05×) | 0.070 s (1.32×) | — | 0.077 s (1.46×) |
| brainf | 0.041 s | 0.030 s (0.74×) | 0.037 s (0.89×) | — | 0.038 s (0.92×) |
| bsearch | 0.812 s | 0.671 s (0.83×) | 0.400 s (0.49×) | — | 0.196 s (0.24×) |
| bwt | 0.225 s | 0.084 s (0.37×) | 0.176 s (0.78×) | — | 0.063 s (0.28×) |
| catalan | 0.295 s | 0.280 s (0.95×) | 0.169 s (0.57×) | — | 0.191 s (0.65×) |
| chacha20 | 0.028 s | 0.030 s (1.05×) | 0.049 s (1.75×) | — | 0.032 s (1.12×) |
| coins | 0.178 s | 0.178 s (1.00×) | 0.181 s (1.02×) | — | 0.183 s (1.03×) |
| collatz | 0.438 s | 0.459 s (1.05×) | 0.857 s (1.95×) | — | 0.336 s (0.77×) |
| components | 0.022 s | 0.023 s (1.07×) | 0.025 s (1.13×) | — | 0.024 s (1.11×) |
| coprime | 0.432 s | 0.431 s (1.00×) | 0.442 s (1.02×) | — | 0.156 s (0.36×) |
| crc32 | 0.029 s | 0.030 s (1.01×) | 0.040 s (1.37×) | — | 0.044 s (1.48×) |
| crc64 | 0.030 s | 0.030 s (1.00×) | 0.030 s (1.02×) | — | 0.030 s (1.01×) |
| csv | 0.118 s | 0.075 s (0.63×) | 0.241 s (2.05×) | — | 0.137 s (1.16×) |
| dct | 0.138 s | 0.268 s (1.94×) | 0.448 s (3.23×) | — | 0.214 s (1.55×) |
| diff | 0.062 s | 0.111 s (1.79×) | 0.124 s (2.00×) | — | 0.052 s (0.83×) |
| dither | 0.179 s | 0.126 s (0.70×) | 0.299 s (1.67×) | — | 0.109 s (0.61×) |
| expr | 0.220 s | 0.150 s (0.68×) | 0.236 s (1.07×) | — | 0.110 s (0.50×) |
| fenwick | 0.086 s | 0.093 s (1.08×) | 0.089 s (1.03×) | — | 0.066 s (0.77×) |
| fft | 0.235 s | 0.230 s (0.98×) | 0.204 s (0.87×) | — | 0.155 s (0.66×) |
| fft_map | 0.235 s | 0.230 s (0.98×) | 0.739 s (3.15×) | — | 0.406 s (1.73×) |
| fib | 0.126 s | 0.119 s (0.94×) | 0.116 s (0.92×) | 0.051 s (0.40×) | 0.057 s (0.45×) |
| fibmod | 0.340 s | 0.343 s (1.01×) | 0.268 s (0.79×) | — | 0.079 s (0.23×) |
| filters | 0.314 s | 0.306 s (0.97×) | 0.189 s (0.60×) | 0.160 s (0.51×) | 0.091 s (0.29×) |
| filters_stencil | 0.314 s | 0.306 s (0.97×) | 0.178 s (0.57×) | — | 0.082 s (0.26×) |
| flood | 0.099 s | 0.130 s (1.31×) | 0.117 s (1.18×) | — | 0.117 s (1.17×) |
| floyd | 0.276 s | 0.168 s (0.61×) | 0.132 s (0.48×) | — | 0.101 s (0.37×) |
| fnv1a | 0.019 s | 0.019 s (1.01×) | 0.030 s (1.57×) | — | 0.032 s (1.71×) |
| gauss | 0.372 s | 0.365 s (0.98×) | 0.188 s (0.50×) | — | 0.147 s (0.40×) |
| gridcheck | 0.281 s | 0.237 s (0.84×) | 0.156 s (0.55×) | — | 0.155 s (0.55×) |
| hashmap | 0.092 s | 0.096 s (1.04×) | 0.100 s (1.09×) | — | 0.076 s (0.82×) |
| heap | 0.118 s | 0.134 s (1.14×) | 0.135 s (1.15×) | — | 0.139 s (1.18×) |
| heat | 0.236 s | 0.513 s (2.17×) | 1.017 s (4.31×) | — | 0.554 s (2.35×) |
| histeq | 0.087 s | 0.091 s (1.04×) | 0.138 s (1.58×) | — | 0.074 s (0.85×) |
| http | — | 1.166 s | 1.393 s | — | 0.884 s |
| http_echo | — | 1.618 s | 1.734 s | — | 1.253 s |
| http_parse | 0.227 s | 0.073 s (0.32×) | 0.200 s (0.88×) | — | 0.168 s (0.74×) |
| http_route | — | 1.429 s | 1.743 s | — | 1.241 s |
| huffman | 0.009 s | 0.010 s (1.05×) | 0.014 s (1.56×) | — | 0.018 s (2.01×) |
| hull | 0.466 s | 0.129 s (0.28×) | 0.146 s (0.31×) | — | 0.129 s (0.28×) |
| ini | 0.143 s | 0.137 s (0.96×) | 0.324 s (2.26×) | — | 0.211 s (1.48×) |
| integral | 0.347 s | 0.339 s (0.97×) | 0.521 s (1.50×) | — | 0.244 s (0.70×) |
| intervals | 0.359 s | 0.106 s (0.29×) | 0.062 s (0.17×) | — | 0.048 s (0.13×) |
| ising | 0.190 s | 0.189 s (1.00×) | 0.159 s (0.84×) | — | 0.094 s (0.50×) |
| json | 0.596 s | 0.349 s (0.59×) | 0.251 s (0.42×) | — | 0.237 s (0.40×) |
| kmeans | 0.755 s | 0.498 s (0.66×) | 0.781 s (1.03×) | — | 0.397 s (0.53×) |
| kmp | 0.105 s | 0.073 s (0.70×) | 0.100 s (0.96×) | — | 0.133 s (1.27×) |
| knapsack | 0.132 s | 0.132 s (1.00×) | 0.076 s (0.57×) | — | 0.078 s (0.59×) |
| knight | 0.460 s | 0.740 s (1.61×) | 0.892 s (1.94×) | — | 0.404 s (0.88×) |
| langton | 0.153 s | 0.149 s (0.97×) | 0.190 s (1.24×) | — | 0.191 s (1.25×) |
| lcs | 0.552 s | 0.470 s (0.85×) | 0.406 s (0.74×) | — | 0.406 s (0.74×) |
| levenshtein | 0.141 s | 0.079 s (0.56×) | 0.160 s (1.13×) | — | 0.080 s (0.57×) |
| life | 0.616 s | 0.866 s (1.41×) | 1.757 s (2.85×) | — | 0.716 s (1.16×) |
| lis | 0.245 s | 0.217 s (0.89×) | 0.116 s (0.47×) | — | 0.116 s (0.47×) |
| lisp | 0.196 s | 0.153 s (0.78×) | 0.276 s (1.41×) | — | 0.149 s (0.76×) |
| lru | 0.038 s | 0.038 s (1.00×) | 0.046 s (1.20×) | — | 0.047 s (1.23×) |
| lu | 0.086 s | 0.087 s (1.01×) | 0.059 s (0.68×) | — | 0.049 s (0.57×) |
| lz77 | 0.007 s | 0.009 s (1.22×) | 0.012 s (1.73×) | — | 0.013 s (1.87×) |
| lzw | 0.057 s | 0.061 s (1.07×) | 0.074 s (1.29×) | — | 0.066 s (1.15×) |
| manacher | 0.045 s | 0.047 s (1.05×) | 0.048 s (1.07×) | — | 0.047 s (1.06×) |
| mandelbrot | 0.585 s | 0.663 s (1.13×) | 0.439 s (0.75×) | 0.187 s (0.32×) | 0.191 s (0.33×) |
| mapcount | 0.048 s | 0.080 s (1.67×) | 0.086 s (1.79×) | — | 0.085 s (1.78×) |
| markdown | 0.201 s | 0.306 s (1.52×) | 0.484 s (2.41×) | — | 0.248 s (1.23×) |
| matchain | 0.035 s | 0.034 s (0.97×) | 0.071 s (2.05×) | — | 0.055 s (1.57×) |
| matmul | 0.155 s | 0.152 s (0.98×) | 0.069 s (0.45×) | 0.418 s (2.70×) | 0.046 s (0.30×) |
| maze | 0.020 s | 0.033 s (1.69×) | 0.023 s (1.16×) | — | 0.024 s (1.22×) |
| md5 | 0.029 s | 0.035 s (1.19×) | 0.037 s (1.25×) | — | 0.034 s (1.14×) |
| millerrabin | 0.589 s | 0.667 s (1.13×) | 1.017 s (1.73×) | — | 0.297 s (0.50×) |
| montecarlo | 0.578 s | 0.594 s (1.03×) | 0.577 s (1.00×) | — | 0.244 s (0.42×) |
| mst | 0.214 s | 0.069 s (0.32×) | 0.070 s (0.33×) | — | 0.065 s (0.31×) |
| murmur3 | 0.012 s | 0.012 s (1.02×) | 0.024 s (2.07×) | — | 0.027 s (2.35×) |
| nbody | 0.106 s | 0.117 s (1.11×) | 0.074 s (0.70×) | — | 0.075 s (0.71×) |
| nqueens | 1.161 s | 1.181 s (1.02×) | 1.253 s (1.08×) | — | 0.490 s (0.42×) |
| numparse | 0.272 s | 0.324 s (1.19×) | 0.293 s (1.08×) | — | 0.227 s (0.84×) |
| pagerank | 0.119 s | 0.057 s (0.48×) | 0.108 s (0.91×) | — | 0.051 s (0.43×) |
| partitions | 0.102 s | 0.093 s (0.90×) | 0.096 s (0.94×) | — | 0.097 s (0.94×) |
| paths | 0.059 s | 0.063 s (1.07×) | 0.061 s (1.05×) | 0.040 s (0.69×) | 0.061 s (1.05×) |
| pip | 0.391 s | 0.332 s (0.85×) | 0.579 s (1.48×) | — | 0.282 s (0.72×) |
| polyeval | 0.147 s | 0.147 s (1.01×) | 0.149 s (1.02×) | — | 0.062 s (0.42×) |
| prefix_sum | 0.207 s | 0.456 s (2.20×) | 0.211 s (1.02×) | 0.168 s (0.81×) | 0.159 s (0.77×) |
| qoi | 0.030 s | 0.042 s (1.38×) | 0.073 s (2.43×) | 0.029 s (0.97×) | 0.046 s (1.53×) |
| radix | 0.107 s | 0.110 s (1.03×) | 0.251 s (2.35×) | — | 0.250 s (2.34×) |
| randwalk | 0.237 s | 0.237 s (1.00×) | 0.418 s (1.77×) | — | 0.185 s (0.78×) |
| rangemin | 0.288 s | 0.377 s (1.31×) | 0.345 s (1.20×) | — | 0.175 s (0.61×) |
| records | 0.022 s | 0.085 s (3.77×) | 0.082 s (3.63×) | 0.057 s (2.52×) | 0.055 s (2.43×) |
| regex | 0.058 s | 0.071 s (1.23×) | 0.070 s (1.22×) | — | 0.038 s (0.66×) |
| rle | 0.027 s | 0.031 s (1.17×) | 0.067 s (2.50×) | — | 0.068 s (2.52×) |
| roman | 0.070 s | 0.205 s (2.91×) | 0.209 s (2.97×) | — | 0.102 s (1.45×) |
| rotate | 0.265 s | 0.359 s (1.35×) | 0.321 s (1.21×) | — | 0.163 s (0.62×) |
| rule110 | 0.367 s | 0.523 s (1.42×) | 1.885 s (5.13×) | — | 1.019 s (2.77×) |
| sandpile | 0.323 s | 0.825 s (2.55×) | 0.749 s (2.32×) | — | 0.770 s (2.38×) |
| scale | 0.432 s | 0.501 s (1.16×) | 0.338 s (0.78×) | 0.352 s (0.82×) | 0.160 s (0.37×) |
| segments | 0.169 s | 0.163 s (0.96×) | 0.133 s (0.78×) | — | 0.068 s (0.40×) |
| select | 0.752 s | 1.182 s (1.57×) | 0.880 s (1.17×) | — | 0.402 s (0.53×) |
| semver | 0.407 s | 0.414 s (1.02×) | 0.527 s (1.29×) | — | 0.280 s (0.69×) |
| sha1 | 0.017 s | 0.018 s (1.09×) | 0.035 s (2.10×) | — | 0.034 s (2.04×) |
| sha256 | 0.014 s | 0.015 s (1.07×) | 0.024 s (1.72×) | — | 0.025 s (1.78×) |
| shuffle | 0.126 s | 0.129 s (1.03×) | 0.174 s (1.38×) | — | 0.186 s (1.48×) |
| sieve | 0.169 s | 0.237 s (1.40×) | 0.447 s (2.64×) | — | 0.229 s (1.35×) |
| siphash | 0.043 s | 0.042 s (0.97×) | 0.028 s (0.66×) | — | 0.016 s (0.37×) |
| sort | 1.806 s | 0.216 s (0.12×) | 0.143 s (0.08×) | 0.136 s (0.08×) | 0.108 s (0.06×) |
| soundex | 0.249 s | 0.306 s (1.23×) | 0.274 s (1.10×) | — | 0.143 s (0.57×) |
| sudoku | 0.249 s | 0.303 s (1.21×) | 0.848 s (3.40×) | — | 0.590 s (2.37×) |
| sum_of_squares | 0.035 s | 0.063 s (1.78×) | 0.019 s (0.54×) | 0.079 s (2.22×) | 0.012 s (0.35×) |
| template | 0.131 s | 0.265 s (2.02×) | 0.302 s (2.30×) | — | 0.176 s (1.34×) |
| tokenize | 0.090 s | 0.045 s (0.50×) | 0.055 s (0.61×) | — | 0.031 s (0.35×) |
| topo | 0.032 s | 0.046 s (1.43×) | 0.063 s (1.94×) | — | 0.049 s (1.52×) |
| totient | 0.171 s | 0.172 s (1.00×) | 0.190 s (1.11×) | — | 0.192 s (1.12×) |
| traffic | 0.454 s | 0.925 s (2.04×) | 0.461 s (1.02×) | — | 0.288 s (0.63×) |
| translit | 0.024 s | 0.044 s (1.82×) | 0.067 s (2.74×) | — | 0.065 s (2.65×) |
| tree | 1.085 s | 1.227 s (1.13×) | 0.318 s (0.29×) | 0.728 s (0.67×) | 0.168 s (0.15×) |
| trie | 0.033 s | 0.058 s (1.74×) | 0.075 s (2.26×) | — | 0.060 s (1.81×) |
| tsp | 0.209 s | 0.291 s (1.39×) | 0.505 s (2.41×) | — | 0.225 s (1.08×) |
| ui | — | — | 0.075 s | — | 0.060 s |
| url | 0.252 s | 0.133 s (0.53×) | 0.344 s (1.36×) | — | 0.167 s (0.66×) |
| utf8 | 0.062 s | 0.074 s (1.19×) | 0.093 s (1.49×) | — | 0.037 s (0.59×) |
| varint | 0.052 s | 0.072 s (1.38×) | 0.126 s (2.42×) | — | 0.121 s (2.31×) |
| vm | 0.021 s | 0.028 s (1.38×) | 0.033 s (1.59×) | — | 0.033 s (1.59×) |
| wordfreq | 0.124 s | 0.059 s (0.48×) | 0.167 s (1.35×) | — | 0.159 s (1.28×) |
| wordwrap | 0.059 s | 0.229 s (3.88×) | 0.210 s (3.55×) | — | 0.172 s (2.91×) |
| xmltags | 0.094 s | 0.063 s (0.67×) | 0.257 s (2.73×) | — | 0.163 s (1.73×) |
| xxhash32 | 0.009 s | 0.010 s (1.07×) | 0.024 s (2.58×) | — | 0.026 s (2.81×) |
| xxhash64 | 0.009 s | 0.010 s (1.05×) | 0.012 s (1.34×) | — | 0.012 s (1.36×) |
| zalgo | 0.026 s | 0.032 s (1.23×) | 0.039 s (1.47×) | — | 0.034 s (1.28×) |

How this was measured: 2026-12-26 01:59 UTC, a GitHub-hosted runner (shared), AMD64 Family 25 Model 1 Stepping 1, AuthenticAMD, 4 cores, Windows 2025Server (10.0.26100); commit 461f6f42ebd4, mimic 0.4.6 (461f6f42e, LLVM 23.1.4); C: clang version 23.1.4, -O3 -march=native; Rust: rustc 1.101.0 (4fe83d837 2026-12-22), -C opt-level=3 -C target-cpu=native; best of 5 runs after a warm-up; Python 3.12.10 for the runner.

### The whole corpus on CI machines (0.4.5, 2026-12-23)

All benchmarks of the corpus on GitHub's CI machines, run [51328449749](https://github.com/mimiccodes/mimic/actions/runs/51328449749): best of 5 runs after a warm-up; each ratio is to C (below 1.0 is faster than C). C and Rust run their sequential versions on one core; Rust + Rayon is the parallel Rust version, where there is one.

Against 0.4.4 (the same kind of machines, [phase pages](https://github.com/mimiccodes/mimic/tree/bench/phases/0.4.4)), Mimic's ratio to C, geometric mean over every benchmark measured in both:

| System | 0.4.4, 1 core | 0.4.5, 1 core | 0.4.4, all cores | 0.4.5, all cores |
|---|---|---|---|---|
| Linux x86-64 | 1.26× | 1.24× | 0.84× | 0.84× |
| macOS arm64 | 1.33× | 1.32× | 0.91× | 0.91× |
| Windows x86-64 | 1.37× | 1.30× | 0.94× | 0.92× |

Faster on one core on all three systems by more than 10%: `aho` 1.48×, `kmp` 1.35×, `huffman` 1.26×, `qoi` 1.25×, `regex` 1.15×. Slower on all three by more than 10%: none. 0.4.5 was mostly new vocabulary (the array core's glyphs), so most of the corpus, written before it, runs as in 0.4.4. The Windows machine of this run is an AMD Zen 3 one, where 0.4.4's was an Intel one, so the Windows comparison is across two kinds of processor.

The held-out set on 0.4.5, on a dedicated AWS c7a.4xlarge (nightly built from 92ba3d2; at least 10 rounds a program; run [51267706180](https://github.com/mimiccodes/mimic/actions/runs/51267706180)): Mimic on one core against C, geometric mean 1.30× (1.24× against the system's C compiler, gcc 13.3). The slowest: `polynomial` 2.51×, `rle` 2.39×, `brackets` 2.25×, `textstats` 2.05×, `csvsum` 2.04×. The stage's goal (at most 1.5×, no program above 3×) is met.

**Linux x86-64** (AMD EPYC 9V74 80-Core Processor, Linux 7.0.0-1020-azure, 4 cores, load average 1.4 at the end)

| Benchmark | C | Rust | Mimic, 1 core | Rust + Rayon, all cores | Mimic, all cores |
|---|---|---|---|---|---|
| adler32 | 0.029 s | 0.029 s (1.00×) | 0.040 s (1.37×) | — | 0.039 s (1.35×) |
| aho | 0.024 s | 0.024 s (0.97×) | 0.066 s (2.73×) | — | 0.064 s (2.65×) |
| anagram | 0.063 s | 0.056 s (0.88×) | 0.071 s (1.12×) | — | 0.054 s (0.86×) |
| base32 | 0.012 s | 0.022 s (1.79×) | 0.021 s (1.74×) | — | 0.012 s (0.98×) |
| base64 | 0.018 s | 0.019 s (1.06×) | 0.041 s (2.35×) | — | 0.027 s (1.52×) |
| bellman | 0.016 s | 0.019 s (1.14×) | 0.064 s (3.91×) | — | 0.038 s (2.34×) |
| bfs | 0.023 s | 0.029 s (1.28×) | 0.040 s (1.78×) | — | 0.030 s (1.30×) |
| bigfact | 0.178 s | 0.169 s (0.95×) | 0.157 s (0.88×) | — | 0.157 s (0.88×) |
| bigmul | 0.146 s | 0.146 s (1.00×) | 0.132 s (0.91×) | — | 0.069 s (0.47×) |
| bipartite | 0.017 s | 0.041 s (2.47×) | 0.037 s (2.23×) | — | 0.025 s (1.50×) |
| bitpack | 0.049 s | 0.045 s (0.92×) | 0.033 s (0.67×) | — | 0.022 s (0.44×) |
| bitset | 0.025 s | 0.024 s (0.96×) | 0.020 s (0.82×) | — | 0.011 s (0.45×) |
| blackscholes | 1.050 s | 0.638 s (0.61×) | 1.087 s (1.03×) | — | 0.397 s (0.38×) |
| bloom | 0.036 s | 0.037 s (1.02×) | 0.059 s (1.64×) | — | 0.052 s (1.43×) |
| brainf | 0.021 s | 0.015 s (0.73×) | 0.018 s (0.83×) | — | 0.018 s (0.83×) |
| bsearch | 0.705 s | 0.570 s (0.81×) | 0.417 s (0.59×) | — | 0.155 s (0.22×) |
| bwt | 0.143 s | 0.048 s (0.33×) | 0.113 s (0.79×) | — | 0.046 s (0.32×) |
| catalan | 0.091 s | 0.244 s (2.68×) | 0.076 s (0.83×) | — | 0.108 s (1.19×) |
| chacha20 | 0.019 s | 0.023 s (1.21×) | 0.046 s (2.45×) | — | 0.021 s (1.14×) |
| coins | 0.139 s | 0.139 s (1.00×) | 0.137 s (0.98×) | — | 0.140 s (1.01×) |
| collatz | 0.390 s | 0.383 s (0.98×) | 0.331 s (0.85×) | — | 0.120 s (0.31×) |
| components | 0.016 s | 0.030 s (1.90×) | 0.018 s (1.14×) | — | 0.017 s (1.09×) |
| coprime | 0.367 s | 0.371 s (1.01×) | 0.358 s (0.98×) | — | 0.127 s (0.35×) |
| crc32 | 0.024 s | 0.024 s (1.00×) | 0.024 s (1.03×) | — | 0.024 s (1.02×) |
| crc64 | 0.024 s | 0.024 s (1.00×) | 0.022 s (0.92×) | — | 0.021 s (0.90×) |
| csv | 0.058 s | 0.049 s (0.84×) | 0.123 s (2.10×) | — | 0.077 s (1.32×) |
| dct | 0.150 s | 0.178 s (1.19×) | 0.312 s (2.08×) | — | 0.169 s (1.13×) |
| diff | 0.042 s | 0.052 s (1.25×) | 0.077 s (1.85×) | — | 0.036 s (0.85×) |
| dither | 0.153 s | 0.096 s (0.63×) | 0.237 s (1.55×) | — | 0.074 s (0.48×) |
| expr | 0.110 s | 0.074 s (0.67×) | 0.158 s (1.44×) | — | 0.075 s (0.68×) |
| fenwick | 0.088 s | 0.092 s (1.05×) | 0.096 s (1.09×) | — | 0.074 s (0.85×) |
| fft | 0.228 s | 0.219 s (0.96×) | 0.872 s (3.82×) | — | 0.361 s (1.58×) |
| fib | 0.091 s | 0.104 s (1.15×) | 0.087 s (0.96×) | 0.038 s (0.42×) | 0.037 s (0.41×) |
| fibmod | 0.295 s | 0.294 s (1.00×) | 0.231 s (0.78×) | — | 0.068 s (0.23×) |
| filters | 0.184 s | 0.134 s (0.73×) | 0.153 s (0.83×) | 0.133 s (0.72×) | 0.066 s (0.36×) |
| filters_stencil | 0.184 s | 0.134 s (0.73×) | 0.136 s (0.74×) | — | 0.058 s (0.32×) |
| flood | 0.104 s | 0.108 s (1.03×) | 0.103 s (0.99×) | — | 0.101 s (0.96×) |
| floyd | 0.219 s | 0.076 s (0.35×) | 0.123 s (0.56×) | — | 0.082 s (0.37×) |
| fnv1a | 0.014 s | 0.014 s (1.01×) | 0.015 s (1.06×) | — | 0.015 s (1.02×) |
| gauss | 0.127 s | 0.128 s (1.01×) | 0.087 s (0.68×) | — | 0.063 s (0.50×) |
| gridcheck | 0.221 s | 0.201 s (0.91×) | 0.132 s (0.60×) | — | 0.132 s (0.60×) |
| hashmap | 0.097 s | 0.102 s (1.05×) | 0.108 s (1.12×) | — | 0.077 s (0.79×) |
| heap | 0.123 s | 0.126 s (1.02×) | 0.117 s (0.95×) | — | 0.125 s (1.02×) |
| heat | 0.206 s | 0.454 s (2.20×) | 0.825 s (4.00×) | — | 0.424 s (2.05×) |
| histeq | 0.068 s | 0.060 s (0.89×) | 0.100 s (1.47×) | — | 0.052 s (0.77×) |
| http | 0.266 s | 0.485 s (1.82×) | 0.361 s (1.36×) | — | 0.310 s (1.17×) |
| http_echo | 0.392 s | 0.702 s (1.79×) | 0.489 s (1.25×) | — | 0.443 s (1.13×) |
| http_parse | 0.056 s | 0.055 s (0.98×) | 0.103 s (1.84×) | — | 0.087 s (1.55×) |
| http_route | 0.373 s | 0.604 s (1.62×) | 0.511 s (1.37×) | — | 0.439 s (1.18×) |
| huffman | 0.004 s | 0.004 s (1.12×) | 0.009 s (2.52×) | — | 0.012 s (3.24×) |
| hull | 0.398 s | 0.111 s (0.28×) | 0.115 s (0.29×) | — | 0.097 s (0.24×) |
| ini | 0.052 s | 0.079 s (1.51×) | 0.200 s (3.82×) | — | 0.135 s (2.57×) |
| integral | 0.182 s | 0.182 s (1.00×) | 0.435 s (2.39×) | — | 0.210 s (1.16×) |
| intervals | 0.266 s | 0.095 s (0.36×) | 0.042 s (0.16×) | — | 0.028 s (0.11×) |
| ising | 0.161 s | 0.148 s (0.92×) | 0.130 s (0.81×) | — | 0.069 s (0.43×) |
| json | 0.239 s | 0.218 s (0.91×) | 0.163 s (0.68×) | — | 0.149 s (0.62×) |
| kmeans | 0.654 s | 0.653 s (1.00×) | 0.671 s (1.03×) | — | 0.353 s (0.54×) |
| kmp | 0.083 s | 0.054 s (0.65×) | 0.085 s (1.03×) | — | 0.075 s (0.91×) |
| knapsack | 0.105 s | 0.105 s (1.00×) | 0.054 s (0.51×) | — | 0.077 s (0.73×) |
| knight | 0.365 s | 0.556 s (1.52×) | 0.742 s (2.03×) | — | 0.345 s (0.95×) |
| langton | 0.175 s | 0.165 s (0.94×) | 0.174 s (0.99×) | — | 0.174 s (0.99×) |
| lcs | 0.243 s | 0.233 s (0.96×) | 0.322 s (1.33×) | — | 0.323 s (1.33×) |
| levenshtein | 0.109 s | 0.055 s (0.50×) | 0.105 s (0.96×) | — | 0.086 s (0.79×) |
| life | 0.550 s | 0.788 s (1.43×) | 1.558 s (2.83×) | — | 0.611 s (1.11×) |
| lis | 0.204 s | 0.187 s (0.91×) | 0.098 s (0.48×) | — | 0.098 s (0.48×) |
| lisp | 0.138 s | 0.111 s (0.80×) | 0.180 s (1.30×) | — | 0.095 s (0.69×) |
| lru | 0.027 s | 0.029 s (1.08×) | 0.034 s (1.28×) | — | 0.034 s (1.29×) |
| lz77 | 0.002 s | 0.003 s (1.12×) | 0.009 s (3.78×) | — | 0.008 s (3.51×) |
| lzw | 0.044 s | 0.045 s (1.01×) | 0.052 s (1.17×) | — | 0.044 s (0.99×) |
| manacher | 0.040 s | 0.041 s (1.02×) | 0.030 s (0.75×) | — | 0.029 s (0.72×) |
| mandelbrot | 0.490 s | 0.570 s (1.16×) | 0.136 s (0.28×) | 0.154 s (0.31×) | 0.051 s (0.10×) |
| mapcount | 0.044 s | 0.064 s (1.44×) | 0.067 s (1.51×) | — | 0.066 s (1.49×) |
| markdown | 0.093 s | 0.153 s (1.64×) | 0.319 s (3.42×) | — | 0.167 s (1.79×) |
| matchain | 0.023 s | 0.025 s (1.10×) | 0.060 s (2.65×) | — | 0.043 s (1.86×) |
| matmul | 0.159 s | 0.159 s (1.00×) | 0.050 s (0.31×) | 0.359 s (2.25×) | 0.029 s (0.18×) |
| maze | 0.013 s | 0.018 s (1.38×) | 0.017 s (1.30×) | — | 0.016 s (1.26×) |
| md5 | 0.023 s | 0.023 s (0.99×) | 0.023 s (1.00×) | — | 0.022 s (0.94×) |
| millerrabin | 0.507 s | 0.585 s (1.15×) | 0.853 s (1.68×) | — | 0.245 s (0.48×) |
| montecarlo | 0.123 s | 0.125 s (1.01×) | 0.124 s (1.01×) | — | 0.059 s (0.48×) |
| mst | 0.160 s | 0.055 s (0.35×) | 0.055 s (0.34×) | — | 0.048 s (0.30×) |
| murmur3 | 0.007 s | 0.007 s (1.02×) | 0.009 s (1.30×) | — | 0.009 s (1.23×) |
| nbody | 0.088 s | 0.094 s (1.06×) | 0.054 s (0.61×) | — | 0.054 s (0.62×) |
| nqueens | 0.957 s | 0.959 s (1.00×) | 1.126 s (1.18×) | — | 0.361 s (0.38×) |
| numparse | 0.170 s | 0.266 s (1.57×) | 0.251 s (1.48×) | — | 0.169 s (0.99×) |
| pagerank | 0.100 s | 0.046 s (0.46×) | 0.104 s (1.04×) | — | 0.044 s (0.44×) |
| partitions | 0.094 s | 0.087 s (0.93×) | 0.089 s (0.95×) | — | 0.089 s (0.96×) |
| paths | 0.048 s | 0.054 s (1.11×) | 0.055 s (1.13×) | 0.033 s (0.69×) | 0.056 s (1.17×) |
| pip | 0.321 s | 0.531 s (1.66×) | 0.460 s (1.43×) | — | 0.224 s (0.70×) |
| polyeval | 0.122 s | 0.122 s (1.00×) | 0.123 s (1.01×) | — | 0.052 s (0.43×) |
| prefix_sum | 0.349 s | 0.392 s (1.13×) | 0.083 s (0.24×) | 0.216 s (0.62×) | 0.081 s (0.23×) |
| qoi | 0.021 s | 0.029 s (1.35×) | 0.053 s (2.51×) | 0.023 s (1.06×) | 0.044 s (2.07×) |
| radix | 0.109 s | 0.111 s (1.02×) | 0.104 s (0.95×) | — | 0.089 s (0.81×) |
| randwalk | 0.107 s | 0.107 s (1.00×) | 0.150 s (1.40×) | — | 0.071 s (0.67×) |
| rangemin | 0.322 s | 0.349 s (1.09×) | 0.357 s (1.11×) | — | 0.179 s (0.56×) |
| records | 0.022 s | 0.094 s (4.29×) | 0.033 s (1.48×) | 0.055 s (2.49×) | 0.020 s (0.93×) |
| regex | 0.042 s | 0.046 s (1.08×) | 0.050 s (1.18×) | — | 0.028 s (0.65×) |
| rle | 0.020 s | 0.019 s (0.94×) | 0.046 s (2.27×) | — | 0.044 s (2.17×) |
| roman | 0.057 s | 0.143 s (2.50×) | 0.156 s (2.72×) | — | 0.071 s (1.24×) |
| rotate | 0.193 s | 0.271 s (1.41×) | 0.233 s (1.21×) | — | 0.136 s (0.71×) |
| rule110 | 0.278 s | 0.488 s (1.76×) | 1.640 s (5.91×) | — | 0.863 s (3.11×) |
| sandpile | 0.168 s | 0.662 s (3.93×) | 0.563 s (3.35×) | — | 0.563 s (3.35×) |
| scale | 0.178 s | 0.410 s (2.30×) | 0.214 s (1.20×) | 0.287 s (1.61×) | 0.096 s (0.54×) |
| segments | 0.088 s | 0.093 s (1.05×) | 0.116 s (1.32×) | — | 0.059 s (0.67×) |
| select | 0.748 s | 1.046 s (1.40×) | 0.544 s (0.73×) | — | 0.347 s (0.46×) |
| semver | 0.260 s | 0.272 s (1.05×) | 0.361 s (1.39×) | — | 0.184 s (0.71×) |
| sha1 | 0.011 s | 0.012 s (1.08×) | 0.021 s (1.97×) | — | 0.021 s (1.93×) |
| sha256 | 0.009 s | 0.009 s (1.07×) | 0.016 s (1.89×) | — | 0.016 s (1.87×) |
| shuffle | 0.149 s | 0.151 s (1.02×) | 0.156 s (1.05×) | — | 0.163 s (1.09×) |
| sieve | 0.143 s | 0.159 s (1.12×) | 0.383 s (2.68×) | — | 0.184 s (1.29×) |
| siphash | 0.032 s | 0.032 s (1.00×) | 0.012 s (0.36×) | — | 0.007 s (0.20×) |
| sort | 0.704 s | 0.194 s (0.28×) | 0.110 s (0.16×) | 0.119 s (0.17×) | 0.068 s (0.10×) |
| soundex | 0.209 s | 0.140 s (0.67×) | 0.222 s (1.06×) | — | 0.111 s (0.53×) |
| sudoku | 0.204 s | 0.250 s (1.22×) | 0.593 s (2.90×) | — | 0.383 s (1.88×) |
| sum_of_squares | 0.014 s | 0.037 s (2.66×) | 0.010 s (0.74×) | 0.021 s (1.55×) | 0.006 s (0.40×) |
| template | 0.080 s | 0.123 s (1.53×) | 0.211 s (2.63×) | — | 0.133 s (1.66×) |
| tokenize | 0.029 s | 0.026 s (0.89×) | 0.036 s (1.22×) | — | 0.019 s (0.67×) |
| topo | 0.024 s | 0.036 s (1.50×) | 0.059 s (2.46×) | — | 0.037 s (1.55×) |
| totient | 0.177 s | 0.183 s (1.03×) | 0.169 s (0.96×) | — | 0.169 s (0.95×) |
| traffic | 0.129 s | 0.739 s (5.74×) | 0.376 s (2.92×) | — | 0.213 s (1.66×) |
| translit | 0.022 s | 0.027 s (1.23×) | 0.057 s (2.62×) | — | 0.056 s (2.56×) |
| tree | 0.461 s | 0.645 s (1.40×) | 0.159 s (0.34×) | 0.418 s (0.90×) | 0.093 s (0.20×) |
| trie | 0.039 s | 0.027 s (0.71×) | 0.039 s (1.00×) | — | 0.030 s (0.79×) |
| tsp | 0.180 s | 0.255 s (1.41×) | 0.487 s (2.70×) | — | 0.215 s (1.19×) |
| ui | — | — | 0.057 s | — | 0.045 s |
| url | 0.071 s | 0.077 s (1.10×) | 0.215 s (3.04×) | — | 0.103 s (1.45×) |
| utf8 | 0.050 s | 0.059 s (1.19×) | 0.072 s (1.46×) | — | 0.026 s (0.53×) |
| varint | 0.060 s | 0.068 s (1.14×) | 0.100 s (1.66×) | — | 0.092 s (1.53×) |
| vm | 0.014 s | 0.019 s (1.32×) | 0.021 s (1.51×) | — | 0.021 s (1.51×) |
| wordfreq | 0.134 s | 0.049 s (0.36×) | 0.132 s (0.98×) | — | 0.105 s (0.78×) |
| wordwrap | 0.035 s | 0.180 s (5.07×) | 0.174 s (4.92×) | — | 0.140 s (3.96×) |
| xmltags | 0.050 s | 0.045 s (0.89×) | 0.170 s (3.37×) | — | 0.108 s (2.15×) |
| xxhash32 | 0.005 s | 0.005 s (1.00×) | 0.009 s (1.72×) | — | 0.008 s (1.61×) |
| xxhash64 | 0.005 s | 0.006 s (1.20×) | 0.005 s (1.12×) | — | 0.005 s (1.07×) |
| zalgo | 0.028 s | 0.032 s (1.15×) | 0.021 s (0.77×) | — | 0.019 s (0.67×) |

How this was measured: 2026-12-23 12:26 UTC, a GitHub-hosted runner (shared), AMD EPYC 9V74 80-Core Processor, 4 cores, 15.6 GB of memory, Linux 7.0.0-1020-azure (#21~24.04.2-Ubuntu SMP PREEMPT Tue Nov 10 01:36:36 UTC 2026); commit 2719dd6e3ad6, mimic 0.4.5 (2719dd6e3, LLVM 23.1.4); C: clang version 23.1.4, -O3 -march=native; Rust: rustc 1.100.1 (20ddd0171 2026-11-25), -C opt-level=3 -C target-cpu=native; best of 5 runs after a warm-up; Python 3.12.3 for the runner.

**macOS arm64** (Apple M1 (Virtual), Darwin 24.6.0, 3 cores, load average 1.8 at the end)

| Benchmark | C | Rust | Mimic, 1 core | Rust + Rayon, all cores | Mimic, all cores |
|---|---|---|---|---|---|
| adler32 | 0.031 s | 0.033 s (1.06×) | 0.085 s (2.71×) | — | 0.049 s (1.55×) |
| aho | 0.021 s | 0.022 s (1.03×) | 0.059 s (2.74×) | — | 0.067 s (3.11×) |
| anagram | 0.037 s | 0.039 s (1.04×) | 0.066 s (1.77×) | — | 0.046 s (1.25×) |
| base32 | 0.013 s | 0.020 s (1.52×) | 0.025 s (1.90×) | — | 0.012 s (0.92×) |
| base64 | 0.013 s | 0.012 s (0.96×) | 0.067 s (5.33×) | — | 0.023 s (1.82×) |
| bellman | 0.016 s | 0.019 s (1.18×) | 0.047 s (2.92×) | — | 0.023 s (1.44×) |
| bfs | 0.013 s | 0.023 s (1.80×) | 0.035 s (2.71×) | — | 0.024 s (1.87×) |
| bigfact | 0.283 s | 0.305 s (1.08×) | 0.486 s (1.72×) | — | 0.464 s (1.64×) |
| bigmul | 0.318 s | 0.300 s (0.94×) | 0.300 s (0.94×) | — | 0.138 s (0.43×) |
| bipartite | 0.013 s | 0.032 s (2.46×) | 0.028 s (2.21×) | — | 0.019 s (1.46×) |
| bitpack | 0.025 s | 0.028 s (1.13×) | 0.039 s (1.54×) | — | 0.019 s (0.74×) |
| bitset | 0.041 s | 0.041 s (1.02×) | 0.041 s (1.02×) | — | 0.017 s (0.41×) |
| blackscholes | 0.607 s | 0.661 s (1.09×) | 0.779 s (1.28×) | — | 0.279 s (0.46×) |
| bloom | 0.038 s | 0.036 s (0.94×) | 0.057 s (1.51×) | — | 0.053 s (1.41×) |
| brainf | 0.019 s | 0.024 s (1.25×) | 0.026 s (1.34×) | — | 0.026 s (1.35×) |
| bsearch | 0.397 s | 0.441 s (1.11×) | 0.362 s (0.91×) | — | 0.124 s (0.31×) |
| bwt | 0.149 s | 0.047 s (0.32×) | 0.100 s (0.67×) | — | 0.043 s (0.29×) |
| catalan | 0.173 s | 0.200 s (1.16×) | 0.119 s (0.69×) | — | 0.138 s (0.80×) |
| chacha20 | 0.019 s | 0.022 s (1.18×) | 0.041 s (2.18×) | — | 0.018 s (0.93×) |
| coins | 0.127 s | 0.134 s (1.05×) | 0.136 s (1.07×) | — | 0.135 s (1.06×) |
| collatz | 0.449 s | 0.461 s (1.03×) | 0.472 s (1.05×) | — | 0.188 s (0.42×) |
| components | 0.018 s | 0.018 s (1.01×) | 0.021 s (1.17×) | — | 0.020 s (1.11×) |
| coprime | 0.378 s | 0.353 s (0.93×) | 0.395 s (1.05×) | — | 0.128 s (0.34×) |
| crc32 | 0.025 s | 0.026 s (1.02×) | 0.030 s (1.17×) | — | 0.028 s (1.10×) |
| crc64 | 0.025 s | 0.026 s (1.04×) | 0.026 s (1.02×) | — | 0.025 s (0.98×) |
| csv | 0.072 s | 0.049 s (0.68×) | 0.150 s (2.10×) | — | 0.095 s (1.32×) |
| dct | 0.160 s | 0.218 s (1.36×) | 0.275 s (1.72×) | — | 0.109 s (0.68×) |
| diff | 0.044 s | 0.059 s (1.34×) | 0.084 s (1.90×) | — | 0.032 s (0.72×) |
| dither | 0.143 s | 0.147 s (1.03×) | 0.274 s (1.91×) | — | 0.099 s (0.69×) |
| expr | 0.091 s | 0.092 s (1.01×) | 0.180 s (1.97×) | — | 0.067 s (0.73×) |
| fenwick | 0.069 s | 0.068 s (0.99×) | 0.075 s (1.10×) | — | 0.059 s (0.86×) |
| fft | 0.152 s | 0.160 s (1.05×) | 0.355 s (2.34×) | — | 0.200 s (1.32×) |
| fib | 0.128 s | 0.138 s (1.07×) | 0.123 s (0.96×) | 0.046 s (0.36×) | 0.046 s (0.36×) |
| fibmod | 0.292 s | 0.292 s (1.00×) | 0.220 s (0.76×) | — | 0.089 s (0.31×) |
| filters | 0.172 s | 0.178 s (1.03×) | 0.127 s (0.74×) | 0.095 s (0.55×) | 0.071 s (0.41×) |
| filters_stencil | 0.180 s | 0.185 s (1.03×) | 0.113 s (0.63×) | — | 0.046 s (0.26×) |
| flood | 0.077 s | 0.085 s (1.10×) | 0.094 s (1.22×) | — | 0.092 s (1.19×) |
| floyd | 0.337 s | 0.175 s (0.52×) | 0.109 s (0.32×) | — | 0.070 s (0.21×) |
| fnv1a | 0.016 s | 0.017 s (1.04×) | 0.021 s (1.27×) | — | 0.023 s (1.43×) |
| gauss | 0.184 s | 0.183 s (0.99×) | 0.237 s (1.29×) | — | 0.159 s (0.86×) |
| gridcheck | 0.122 s | 0.105 s (0.86×) | 0.090 s (0.74×) | — | 0.089 s (0.73×) |
| hashmap | 0.056 s | 0.058 s (1.05×) | 0.087 s (1.57×) | — | 0.079 s (1.42×) |
| heap | 0.080 s | 0.105 s (1.32×) | 0.112 s (1.41×) | — | 0.127 s (1.59×) |
| heat | 0.423 s | 0.538 s (1.27×) | 0.753 s (1.78×) | — | 0.417 s (0.99×) |
| histeq | 0.110 s | 0.107 s (0.97×) | 0.142 s (1.29×) | — | 0.055 s (0.50×) |
| http | 0.347 s | 0.415 s (1.19×) | 0.538 s (1.55×) | — | 0.460 s (1.32×) |
| http_echo | 0.419 s | 0.486 s (1.16×) | 0.734 s (1.75×) | — | 0.601 s (1.43×) |
| http_parse | 0.089 s | 0.058 s (0.65×) | 0.144 s (1.62×) | — | 0.105 s (1.19×) |
| http_route | 0.400 s | 0.444 s (1.11×) | 0.557 s (1.39×) | — | 0.547 s (1.37×) |
| huffman | 0.005 s | 0.006 s (1.05×) | 0.009 s (1.67×) | — | 0.010 s (1.90×) |
| hull | 0.245 s | 0.089 s (0.37×) | 0.102 s (0.42×) | — | 0.083 s (0.34×) |
| ini | 0.083 s | 0.076 s (0.92×) | 0.214 s (2.58×) | — | 0.118 s (1.42×) |
| integral | 0.194 s | 0.192 s (0.99×) | 0.240 s (1.23×) | — | 0.121 s (0.62×) |
| intervals | 0.205 s | 0.071 s (0.35×) | 0.040 s (0.20×) | — | 0.025 s (0.12×) |
| ising | 0.171 s | 0.172 s (1.00×) | 0.094 s (0.55×) | — | 0.048 s (0.28×) |
| json | 0.240 s | 0.153 s (0.64×) | 0.188 s (0.78×) | — | 0.167 s (0.70×) |
| kmeans | 0.667 s | 0.480 s (0.72×) | 0.693 s (1.04×) | — | 0.528 s (0.79×) |
| kmp | 0.093 s | 0.092 s (0.99×) | 0.121 s (1.30×) | — | 0.109 s (1.17×) |
| knapsack | 0.096 s | 0.098 s (1.03×) | 0.105 s (1.10×) | — | 0.163 s (1.71×) |
| knight | 0.327 s | 0.556 s (1.70×) | 0.877 s (2.68×) | — | 0.401 s (1.23×) |
| langton | 0.134 s | 0.135 s (1.01×) | 0.276 s (2.06×) | — | 0.277 s (2.07×) |
| lcs | 0.832 s | 0.799 s (0.96×) | 0.344 s (0.41×) | — | 0.344 s (0.41×) |
| levenshtein | 0.054 s | 0.068 s (1.27×) | 0.174 s (3.25×) | — | 0.144 s (2.69×) |
| life | 0.565 s | 0.826 s (1.46×) | 1.273 s (2.25×) | — | 0.731 s (1.29×) |
| lis | 0.184 s | 0.093 s (0.50×) | 0.102 s (0.56×) | — | 0.102 s (0.56×) |
| lisp | 0.128 s | 0.114 s (0.89×) | 0.188 s (1.47×) | — | 0.108 s (0.85×) |
| lru | 0.028 s | 0.030 s (1.09×) | 0.036 s (1.31×) | — | 0.037 s (1.34×) |
| lz77 | 0.004 s | 0.005 s (1.15×) | 0.008 s (1.74×) | — | 0.008 s (1.77×) |
| lzw | 0.047 s | 0.043 s (0.92×) | 0.064 s (1.36×) | — | 0.057 s (1.21×) |
| manacher | 0.037 s | 0.039 s (1.06×) | 0.034 s (0.92×) | — | 0.035 s (0.96×) |
| mandelbrot | 0.672 s | 0.705 s (1.05×) | 0.426 s (0.63×) | 0.275 s (0.41×) | 0.182 s (0.27×) |
| mapcount | 0.039 s | 0.077 s (1.98×) | 0.073 s (1.86×) | — | 0.075 s (1.91×) |
| markdown | 0.122 s | 0.173 s (1.42×) | 0.375 s (3.08×) | — | 0.189 s (1.55×) |
| matchain | 0.022 s | 0.023 s (1.06×) | 0.050 s (2.31×) | — | 0.059 s (2.75×) |
| matmul | 0.199 s | 0.201 s (1.01×) | 0.040 s (0.20×) | 0.356 s (1.79×) | 0.039 s (0.20×) |
| maze | 0.013 s | 0.021 s (1.64×) | 0.016 s (1.31×) | — | 0.017 s (1.37×) |
| md5 | 0.036 s | 0.032 s (0.87×) | 0.031 s (0.86×) | — | 0.028 s (0.77×) |
| millerrabin | 0.494 s | 0.514 s (1.04×) | 1.243 s (2.51×) | — | 0.505 s (1.02×) |
| montecarlo | 0.307 s | 0.236 s (0.77×) | 0.319 s (1.04×) | — | 0.160 s (0.52×) |
| mst | 0.131 s | 0.051 s (0.39×) | 0.056 s (0.42×) | — | 0.054 s (0.41×) |
| murmur3 | 0.009 s | 0.010 s (1.07×) | 0.016 s (1.73×) | — | 0.018 s (1.89×) |
| nbody | 0.043 s | 0.055 s (1.28×) | 0.043 s (1.00×) | — | 0.043 s (1.00×) |
| nqueens | 1.033 s | 1.034 s (1.00×) | 1.065 s (1.03×) | — | 0.424 s (0.41×) |
| numparse | 0.190 s | 0.221 s (1.16×) | 0.281 s (1.48×) | — | 0.226 s (1.19×) |
| pagerank | 0.081 s | 0.037 s (0.46×) | 0.071 s (0.88×) | — | 0.047 s (0.58×) |
| partitions | 0.063 s | 0.059 s (0.94×) | 0.066 s (1.05×) | — | 0.065 s (1.04×) |
| paths | 0.047 s | 0.049 s (1.03×) | 0.054 s (1.14×) | 0.034 s (0.72×) | 0.055 s (1.15×) |
| pip | 0.415 s | 0.532 s (1.28×) | 0.620 s (1.50×) | — | 0.258 s (0.62×) |
| polyeval | 0.109 s | 0.122 s (1.12×) | 0.109 s (1.00×) | — | 0.048 s (0.44×) |
| prefix_sum | 0.127 s | 0.249 s (1.96×) | 0.132 s (1.04×) | 0.108 s (0.85×) | 0.118 s (0.93×) |
| qoi | 0.023 s | 0.027 s (1.19×) | 0.052 s (2.28×) | 0.021 s (0.90×) | 0.041 s (1.79×) |
| radix | 0.074 s | 0.078 s (1.05×) | 0.139 s (1.88×) | — | 0.125 s (1.68×) |
| randwalk | 0.266 s | 0.267 s (1.00×) | 0.204 s (0.77×) | — | 0.089 s (0.33×) |
| rangemin | 0.198 s | 0.203 s (1.02×) | 0.266 s (1.34×) | — | 0.126 s (0.64×) |
| records | 0.015 s | 0.039 s (2.61×) | 0.029 s (1.90×) | 0.036 s (2.39×) | 0.024 s (1.58×) |
| regex | 0.064 s | 0.067 s (1.04×) | 0.073 s (1.15×) | — | 0.035 s (0.55×) |
| rle | 0.019 s | 0.023 s (1.21×) | 0.049 s (2.65×) | — | 0.046 s (2.45×) |
| roman | 0.062 s | 0.119 s (1.92×) | 0.153 s (2.48×) | — | 0.072 s (1.17×) |
| rotate | 0.235 s | 0.412 s (1.76×) | 0.331 s (1.41×) | — | 0.190 s (0.81×) |
| rule110 | 0.469 s | 0.509 s (1.08×) | 0.723 s (1.54×) | — | 0.576 s (1.23×) |
| sandpile | 0.525 s | 0.664 s (1.26×) | 0.600 s (1.14×) | — | 0.601 s (1.14×) |
| scale | 0.177 s | 0.290 s (1.64×) | 0.167 s (0.95×) | 0.178 s (1.01×) | 0.080 s (0.45×) |
| segments | 0.108 s | 0.168 s (1.56×) | 0.103 s (0.95×) | — | 0.046 s (0.43×) |
| select | 0.727 s | 0.777 s (1.07×) | 0.678 s (0.93×) | — | 0.414 s (0.57×) |
| semver | 0.264 s | 0.236 s (0.89×) | 0.416 s (1.57×) | — | 0.220 s (0.83×) |
| sha1 | 0.024 s | 0.024 s (1.00×) | 0.031 s (1.30×) | — | 0.030 s (1.26×) |
| sha256 | 0.015 s | 0.016 s (1.05×) | 0.019 s (1.26×) | — | 0.020 s (1.32×) |
| shuffle | 0.094 s | 0.098 s (1.04×) | 0.125 s (1.33×) | — | 0.125 s (1.33×) |
| sieve | 0.198 s | 0.241 s (1.22×) | 0.642 s (3.24×) | — | 0.284 s (1.43×) |
| siphash | 0.036 s | 0.036 s (1.01×) | 0.043 s (1.20×) | — | 0.022 s (0.60×) |
| sort | 1.032 s | 0.160 s (0.15×) | 0.101 s (0.10×) | 0.139 s (0.14×) | 0.088 s (0.09×) |
| soundex | 0.190 s | 0.155 s (0.82×) | 0.231 s (1.22×) | — | 0.118 s (0.62×) |
| sudoku | 0.269 s | 0.253 s (0.94×) | 0.892 s (3.31×) | — | 0.599 s (2.22×) |
| sum_of_squares | 0.031 s | 0.048 s (1.54×) | 0.019 s (0.61×) | 0.037 s (1.20×) | 0.011 s (0.36×) |
| template | 0.103 s | 0.161 s (1.56×) | 0.269 s (2.60×) | — | 0.194 s (1.88×) |
| tokenize | 0.054 s | 0.031 s (0.57×) | 0.039 s (0.73×) | — | 0.022 s (0.41×) |
| topo | 0.020 s | 0.039 s (1.96×) | 0.043 s (2.13×) | — | 0.035 s (1.72×) |
| totient | 0.160 s | 0.163 s (1.02×) | 0.191 s (1.19×) | — | 0.193 s (1.21×) |
| traffic | 0.254 s | 0.297 s (1.17×) | 0.291 s (1.14×) | — | 0.263 s (1.03×) |
| translit | 0.027 s | 0.048 s (1.74×) | 0.062 s (2.24×) | — | 0.053 s (1.92×) |
| tree | 0.323 s | 0.354 s (1.10×) | 0.179 s (0.55×) | 0.257 s (0.80×) | 0.099 s (0.31×) |
| trie | 0.028 s | 0.039 s (1.40×) | 0.045 s (1.62×) | — | 0.042 s (1.49×) |
| tsp | 0.159 s | 0.287 s (1.81×) | 0.383 s (2.41×) | — | 0.192 s (1.21×) |
| ui | — | — | 0.105 s | — | 0.083 s |
| url | 0.104 s | 0.088 s (0.85×) | 0.267 s (2.57×) | — | 0.120 s (1.16×) |
| utf8 | 0.053 s | 0.061 s (1.16×) | 0.075 s (1.41×) | — | 0.030 s (0.56×) |
| varint | 0.038 s | 0.045 s (1.19×) | 0.084 s (2.22×) | — | 0.087 s (2.28×) |
| vm | 0.015 s | 0.016 s (1.06×) | 0.022 s (1.46×) | — | 0.022 s (1.46×) |
| wordfreq | 0.079 s | 0.046 s (0.58×) | 0.160 s (2.01×) | — | 0.133 s (1.67×) |
| wordwrap | 0.053 s | 0.128 s (2.41×) | 0.178 s (3.35×) | — | 0.141 s (2.65×) |
| xmltags | 0.074 s | 0.049 s (0.66×) | 0.224 s (3.03×) | — | 0.145 s (1.95×) |
| xxhash32 | 0.008 s | 0.008 s (0.99×) | 0.013 s (1.58×) | — | 0.016 s (1.92×) |
| xxhash64 | 0.006 s | 0.006 s (1.04×) | 0.009 s (1.41×) | — | 0.008 s (1.34×) |
| zalgo | 0.021 s | 0.031 s (1.49×) | 0.028 s (1.33×) | — | 0.027 s (1.32×) |

How this was measured: 2026-12-23 12:29 UTC, a GitHub-hosted runner (shared), Apple M1 (Virtual), 3 cores, 7.0 GB of memory, Darwin 24.6.0 (Darwin Kernel Version 24.6.0: Sun Oct 11 23:44:11 PDT 2026; root:xnu-11417.140.6); commit 2719dd6e3ad6, mimic 0.4.5 (2719dd6e3, LLVM 23.1.4); C: clang version 23.1.4, -O3 -mcpu=native; Rust: rustc 1.100.1 (20ddd0171 2026-11-25), -C opt-level=3 -C target-cpu=native; best of 5 runs after a warm-up; Python 3.15.3 for the runner.

**Windows x86-64** (AMD64 Family 25 Model 1 Stepping 1, AuthenticAMD, Windows 2025Server, 4 cores, load average 0.0 at the end)

| Benchmark | C | Rust | Mimic, 1 core | Rust + Rayon, all cores | Mimic, all cores |
|---|---|---|---|---|---|
| adler32 | 0.035 s | 0.036 s (1.01×) | 0.058 s (1.67×) | — | 0.061 s (1.75×) |
| aho | 0.034 s | 0.036 s (1.04×) | 0.077 s (2.23×) | — | 0.130 s (3.78×) |
| anagram | 0.062 s | 0.073 s (1.18×) | 0.098 s (1.58×) | — | 0.075 s (1.20×) |
| base32 | 0.018 s | 0.037 s (2.01×) | 0.032 s (1.75×) | — | 0.023 s (1.25×) |
| base64 | 0.019 s | 0.022 s (1.18×) | 0.074 s (3.94×) | — | 0.058 s (3.08×) |
| bellman | 0.025 s | 0.025 s (0.97×) | 0.081 s (3.19×) | — | 0.052 s (2.05×) |
| bfs | 0.027 s | 0.036 s (1.33×) | 0.052 s (1.95×) | — | 0.048 s (1.79×) |
| bigfact | 0.203 s | 0.204 s (1.01×) | 0.186 s (0.92×) | — | 0.186 s (0.92×) |
| bigmul | 0.211 s | 0.208 s (0.98×) | 0.246 s (1.17×) | — | 0.138 s (0.66×) |
| bipartite | 0.026 s | 0.070 s (2.66×) | 0.039 s (1.48×) | — | 0.029 s (1.10×) |
| bitpack | 0.038 s | 0.038 s (1.00×) | 0.063 s (1.64×) | — | 0.052 s (1.36×) |
| bitset | 0.046 s | 0.046 s (1.02×) | 0.047 s (1.03×) | — | 0.028 s (0.62×) |
| blackscholes | 1.326 s | 0.968 s (0.73×) | 1.571 s (1.18×) | — | 0.586 s (0.44×) |
| bloom | 0.054 s | 0.057 s (1.05×) | 0.072 s (1.32×) | — | 0.085 s (1.57×) |
| brainf | 0.042 s | 0.033 s (0.77×) | 0.037 s (0.86×) | — | 0.037 s (0.88×) |
| bsearch | 0.826 s | 0.679 s (0.82×) | 0.457 s (0.55×) | — | 0.205 s (0.25×) |
| bwt | 0.226 s | 0.085 s (0.38×) | 0.175 s (0.77×) | — | 0.067 s (0.30×) |
| catalan | 0.297 s | 0.281 s (0.95×) | 0.170 s (0.57×) | — | 0.301 s (1.01×) |
| chacha20 | 0.030 s | 0.031 s (1.04×) | 0.051 s (1.73×) | — | 0.033 s (1.13×) |
| coins | 0.180 s | 0.181 s (1.01×) | 0.198 s (1.10×) | — | 0.201 s (1.12×) |
| collatz | 0.441 s | 0.460 s (1.04×) | 0.860 s (1.95×) | — | 0.334 s (0.76×) |
| components | 0.024 s | 0.025 s (1.05×) | 0.026 s (1.10×) | — | 0.027 s (1.13×) |
| coprime | 0.434 s | 0.434 s (1.00×) | 0.447 s (1.03×) | — | 0.168 s (0.39×) |
| crc32 | 0.031 s | 0.032 s (1.02×) | 0.046 s (1.49×) | — | 0.052 s (1.70×) |
| crc64 | 0.031 s | 0.032 s (1.03×) | 0.032 s (1.01×) | — | 0.032 s (1.02×) |
| csv | 0.118 s | 0.081 s (0.68×) | 0.270 s (2.28×) | — | 0.153 s (1.29×) |
| dct | 0.143 s | 0.223 s (1.56×) | 0.460 s (3.22×) | — | 0.243 s (1.70×) |
| diff | 0.063 s | 0.117 s (1.85×) | 0.126 s (2.00×) | — | 0.054 s (0.86×) |
| dither | 0.180 s | 0.128 s (0.71×) | 0.309 s (1.72×) | — | 0.114 s (0.63×) |
| expr | 0.221 s | 0.146 s (0.66×) | 0.253 s (1.14×) | — | 0.125 s (0.57×) |
| fenwick | 0.089 s | 0.094 s (1.05×) | 0.092 s (1.03×) | — | 0.073 s (0.81×) |
| fft | 0.253 s | 0.244 s (0.97×) | 0.760 s (3.01×) | — | 0.414 s (1.64×) |
| fib | 0.127 s | 0.119 s (0.94×) | 0.108 s (0.85×) | 0.056 s (0.44×) | 0.054 s (0.42×) |
| fibmod | 0.342 s | 0.344 s (1.01×) | 0.269 s (0.79×) | — | 0.084 s (0.24×) |
| filters | 0.315 s | 0.308 s (0.98×) | 0.190 s (0.60×) | 0.162 s (0.52×) | 0.092 s (0.29×) |
| filters_stencil | 0.315 s | 0.308 s (0.98×) | 0.180 s (0.57×) | — | 0.083 s (0.26×) |
| flood | 0.102 s | 0.135 s (1.32×) | 0.123 s (1.20×) | — | 0.122 s (1.19×) |
| floyd | 0.277 s | 0.174 s (0.63×) | 0.132 s (0.48×) | — | 0.101 s (0.36×) |
| fnv1a | 0.020 s | 0.021 s (1.02×) | 0.032 s (1.58×) | — | 0.035 s (1.72×) |
| gauss | 0.374 s | 0.366 s (0.98×) | 0.191 s (0.51×) | — | 0.144 s (0.39×) |
| gridcheck | 0.281 s | 0.214 s (0.76×) | 0.162 s (0.58×) | — | 0.161 s (0.57×) |
| hashmap | 0.125 s | 0.128 s (1.03×) | 0.140 s (1.13×) | — | 0.104 s (0.84×) |
| heap | 0.126 s | 0.142 s (1.12×) | 0.147 s (1.17×) | — | 0.153 s (1.21×) |
| heat | 0.237 s | 0.519 s (2.19×) | 1.020 s (4.31×) | — | 0.557 s (2.35×) |
| histeq | 0.089 s | 0.093 s (1.05×) | 0.147 s (1.66×) | — | 0.080 s (0.90×) |
| http | — | 1.169 s | 1.365 s | — | 0.881 s |
| http_echo | — | 1.652 s | 1.720 s | — | 1.269 s |
| http_parse | 0.228 s | 0.074 s (0.32×) | 0.228 s (1.00×) | — | 0.191 s (0.84×) |
| http_route | — | 1.516 s | 1.749 s | — | 1.259 s |
| huffman | 0.010 s | 0.011 s (1.09×) | 0.016 s (1.59×) | — | 0.020 s (2.08×) |
| hull | 0.473 s | 0.134 s (0.28×) | 0.153 s (0.32×) | — | 0.134 s (0.28×) |
| ini | 0.144 s | 0.146 s (1.01×) | 0.389 s (2.70×) | — | 0.243 s (1.69×) |
| integral | 0.531 s | 0.564 s (1.06×) | 0.791 s (1.49×) | — | 0.296 s (0.56×) |
| intervals | 0.362 s | 0.110 s (0.30×) | 0.070 s (0.19×) | — | 0.052 s (0.14×) |
| ising | 0.191 s | 0.195 s (1.02×) | 0.161 s (0.84×) | — | 0.096 s (0.50×) |
| json | 0.617 s | 0.374 s (0.61×) | 0.272 s (0.44×) | — | 0.255 s (0.41×) |
| kmeans | 0.763 s | 0.500 s (0.65×) | 0.835 s (1.09×) | — | 0.420 s (0.55×) |
| kmp | 0.106 s | 0.063 s (0.59×) | 0.104 s (0.98×) | — | 0.151 s (1.42×) |
| knapsack | 0.134 s | 0.134 s (1.00×) | 0.081 s (0.60×) | — | 0.092 s (0.69×) |
| knight | 0.454 s | 0.747 s (1.65×) | 0.891 s (1.96×) | — | 0.433 s (0.95×) |
| langton | 0.154 s | 0.150 s (0.97×) | 0.192 s (1.24×) | — | 0.192 s (1.24×) |
| lcs | 0.556 s | 0.482 s (0.87×) | 0.409 s (0.73×) | — | 0.407 s (0.73×) |
| levenshtein | 0.141 s | 0.079 s (0.56×) | 0.167 s (1.19×) | — | 0.138 s (0.98×) |
| life | 0.615 s | 0.868 s (1.41×) | 1.775 s (2.89×) | — | 0.719 s (1.17×) |
| lis | 0.246 s | 0.218 s (0.89×) | 0.117 s (0.48×) | — | 0.117 s (0.47×) |
| lisp | 0.197 s | 0.157 s (0.80×) | 0.328 s (1.67×) | — | 0.180 s (0.92×) |
| lru | 0.040 s | 0.040 s (1.01×) | 0.050 s (1.25×) | — | 0.049 s (1.23×) |
| lz77 | 0.008 s | 0.010 s (1.21×) | 0.014 s (1.75×) | — | 0.015 s (1.82×) |
| lzw | 0.059 s | 0.063 s (1.05×) | 0.075 s (1.26×) | — | 0.067 s (1.13×) |
| manacher | 0.047 s | 0.050 s (1.05×) | 0.051 s (1.08×) | — | 0.050 s (1.06×) |
| mandelbrot | 0.585 s | 0.664 s (1.13×) | 0.440 s (0.75×) | 0.187 s (0.32×) | 0.193 s (0.33×) |
| mapcount | 0.052 s | 0.082 s (1.58×) | 0.095 s (1.81×) | — | 0.097 s (1.85×) |
| markdown | 0.203 s | 0.321 s (1.59×) | 0.543 s (2.68×) | — | 0.277 s (1.37×) |
| matchain | 0.036 s | 0.035 s (0.98×) | 0.073 s (2.01×) | — | 0.046 s (1.27×) |
| matmul | 0.162 s | 0.140 s (0.86×) | 0.076 s (0.47×) | 0.534 s (3.30×) | 0.050 s (0.31×) |
| maze | 0.021 s | 0.035 s (1.64×) | 0.025 s (1.19×) | — | 0.026 s (1.23×) |
| md5 | 0.031 s | 0.037 s (1.18×) | 0.038 s (1.23×) | — | 0.035 s (1.14×) |
| millerrabin | 0.591 s | 0.670 s (1.13×) | 1.022 s (1.73×) | — | 0.299 s (0.51×) |
| montecarlo | 0.579 s | 0.596 s (1.03×) | 0.579 s (1.00×) | — | 0.244 s (0.42×) |
| mst | 0.216 s | 0.071 s (0.33×) | 0.074 s (0.34×) | — | 0.068 s (0.31×) |
| murmur3 | 0.013 s | 0.013 s (1.03×) | 0.027 s (2.15×) | — | 0.029 s (2.35×) |
| nbody | 0.107 s | 0.118 s (1.10×) | 0.076 s (0.72×) | — | 0.077 s (0.72×) |
| nqueens | 1.162 s | 1.185 s (1.02×) | 1.255 s (1.08×) | — | 0.482 s (0.42×) |
| numparse | 0.274 s | 0.335 s (1.22×) | 0.421 s (1.54×) | — | 0.303 s (1.11×) |
| pagerank | 0.122 s | 0.061 s (0.50×) | 0.119 s (0.98×) | — | 0.058 s (0.47×) |
| partitions | 0.104 s | 0.095 s (0.91×) | 0.098 s (0.94×) | — | 0.099 s (0.95×) |
| paths | 0.064 s | 0.067 s (1.05×) | 0.065 s (1.02×) | 0.044 s (0.68×) | 0.065 s (1.02×) |
| pip | 0.391 s | 0.336 s (0.86×) | 0.585 s (1.50×) | — | 0.287 s (0.74×) |
| polyeval | 0.149 s | 0.149 s (1.00×) | 0.151 s (1.01×) | — | 0.064 s (0.43×) |
| prefix_sum | 0.220 s | 0.482 s (2.18×) | 0.223 s (1.01×) | 0.172 s (0.78×) | 0.163 s (0.74×) |
| qoi | 0.032 s | 0.044 s (1.37×) | 0.077 s (2.40×) | 0.034 s (1.05×) | 0.048 s (1.49×) |
| radix | 0.116 s | 0.119 s (1.03×) | 0.263 s (2.27×) | — | 0.266 s (2.29×) |
| randwalk | 0.238 s | 0.238 s (1.00×) | 0.419 s (1.76×) | — | 0.188 s (0.79×) |
| rangemin | 0.352 s | 0.549 s (1.56×) | 0.440 s (1.25×) | — | 0.218 s (0.62×) |
| records | 0.026 s | 0.094 s (3.57×) | 0.094 s (3.58×) | 0.066 s (2.53×) | 0.062 s (2.35×) |
| regex | 0.061 s | 0.075 s (1.24×) | 0.073 s (1.19×) | — | 0.041 s (0.67×) |
| rle | 0.028 s | 0.033 s (1.19×) | 0.072 s (2.61×) | — | 0.074 s (2.68×) |
| roman | 0.072 s | 0.209 s (2.92×) | 0.227 s (3.16×) | — | 0.110 s (1.54×) |
| rotate | 0.275 s | 0.373 s (1.36×) | 0.336 s (1.22×) | — | 0.221 s (0.80×) |
| rule110 | 0.371 s | 0.525 s (1.41×) | 1.896 s (5.10×) | — | 1.025 s (2.76×) |
| sandpile | 0.326 s | 0.828 s (2.54×) | 0.757 s (2.32×) | — | 0.775 s (2.38×) |
| scale | 0.435 s | 0.517 s (1.19×) | 0.343 s (0.79×) | 0.355 s (0.82×) | 0.163 s (0.38×) |
| segments | 0.170 s | 0.164 s (0.96×) | 0.133 s (0.78×) | — | 0.069 s (0.41×) |
| select | 0.763 s | 1.223 s (1.60×) | 0.955 s (1.25×) | — | 0.563 s (0.74×) |
| semver | 0.408 s | 0.419 s (1.03×) | 0.588 s (1.44×) | — | 0.322 s (0.79×) |
| sha1 | 0.018 s | 0.021 s (1.11×) | 0.038 s (2.04×) | — | 0.036 s (1.97×) |
| sha256 | 0.016 s | 0.017 s (1.08×) | 0.027 s (1.68×) | — | 0.027 s (1.72×) |
| shuffle | 0.169 s | 0.176 s (1.04×) | 0.225 s (1.33×) | — | 0.236 s (1.39×) |
| sieve | 0.176 s | 0.244 s (1.38×) | 0.453 s (2.57×) | — | 0.220 s (1.25×) |
| siphash | 0.044 s | 0.044 s (0.98×) | 0.030 s (0.67×) | — | 0.018 s (0.40×) |
| sort | 1.810 s | 0.221 s (0.12×) | 0.159 s (0.09×) | 0.139 s (0.08×) | 0.119 s (0.07×) |
| soundex | 0.251 s | 0.306 s (1.22×) | 0.301 s (1.20×) | — | 0.156 s (0.62×) |
| sudoku | 0.251 s | 0.303 s (1.21×) | 0.840 s (3.34×) | — | 0.588 s (2.34×) |
| sum_of_squares | 0.037 s | 0.065 s (1.76×) | 0.020 s (0.55×) | 0.083 s (2.25×) | 0.014 s (0.38×) |
| template | 0.132 s | 0.259 s (1.96×) | 0.397 s (3.00×) | — | 0.216 s (1.63×) |
| tokenize | 0.091 s | 0.047 s (0.52×) | 0.061 s (0.67×) | — | 0.035 s (0.39×) |
| topo | 0.034 s | 0.064 s (1.88×) | 0.072 s (2.11×) | — | 0.055 s (1.61×) |
| totient | 0.200 s | 0.207 s (1.03×) | 0.210 s (1.05×) | — | 0.213 s (1.07×) |
| traffic | 0.455 s | 0.926 s (2.04×) | 0.463 s (1.02×) | — | 0.287 s (0.63×) |
| translit | 0.026 s | 0.046 s (1.76×) | 0.070 s (2.70×) | — | 0.067 s (2.57×) |
| tree | 1.175 s | 1.377 s (1.17×) | 0.374 s (0.32×) | 0.840 s (0.71×) | 0.259 s (0.22×) |
| trie | 0.037 s | 0.071 s (1.89×) | 0.091 s (2.42×) | — | 0.070 s (1.87×) |
| tsp | 0.215 s | 0.295 s (1.37×) | 0.538 s (2.51×) | — | 0.255 s (1.19×) |
| ui | — | — | 0.096 s | — | 0.071 s |
| url | 0.254 s | 0.131 s (0.52×) | 0.387 s (1.52×) | — | 0.189 s (0.75×) |
| utf8 | 0.064 s | 0.077 s (1.19×) | 0.094 s (1.46×) | — | 0.039 s (0.60×) |
| varint | 0.055 s | 0.077 s (1.39×) | 0.131 s (2.36×) | — | 0.124 s (2.25×) |
| vm | 0.023 s | 0.030 s (1.32×) | 0.035 s (1.53×) | — | 0.035 s (1.52×) |
| wordfreq | 0.126 s | 0.061 s (0.48×) | 0.180 s (1.43×) | — | 0.173 s (1.37×) |
| wordwrap | 0.061 s | 0.244 s (3.98×) | 0.265 s (4.31×) | — | 0.215 s (3.50×) |
| xmltags | 0.096 s | 0.065 s (0.68×) | 0.306 s (3.19×) | — | 0.194 s (2.02×) |
| xxhash32 | 0.011 s | 0.012 s (1.03×) | 0.029 s (2.56×) | — | 0.031 s (2.80×) |
| xxhash64 | 0.011 s | 0.011 s (1.05×) | 0.014 s (1.33×) | — | 0.014 s (1.35×) |
| zalgo | 0.030 s | 0.035 s (1.18×) | 0.043 s (1.46×) | — | 0.037 s (1.25×) |

How this was measured: 2026-12-23 12:42 UTC, a GitHub-hosted runner (shared), AMD64 Family 25 Model 1 Stepping 1, AuthenticAMD, 4 cores, Windows 2025Server (10.0.26100); commit 2719dd6e3ad6, mimic 0.4.5 (2719dd6e3, LLVM 23.1.4); C: clang version 23.1.4, -O3 -march=native; Rust: rustc 1.100.1 (20ddd0171 2026-11-25), -C opt-level=3 -C target-cpu=native; best of 5 runs after a warm-up; Python 3.12.10 for the runner.

### The whole corpus on CI machines (0.4.4, 2026-12-19)

All benchmarks of the corpus on GitHub's CI machines, run [50517790583](https://github.com/mimiccodes/mimic/actions/runs/50517790583): best of 5 runs after a warm-up; each ratio is to C (below 1.0 is faster than C). C and Rust run their sequential versions on one core; Rust + Rayon is the parallel Rust version, where there is one.

Against 0.4.3 (the same kind of machines, [phase pages](https://github.com/mimiccodes/mimic/tree/bench/phases/0.4.3)), Mimic's ratio to C, geometric mean over every benchmark measured in both:

| System | 0.4.3, 1 core | 0.4.4, 1 core | 0.4.3, all cores | 0.4.4, all cores |
|---|---|---|---|---|
| Linux x86-64 | 2.27× | 1.26× | 1.41× | 0.84× |
| macOS arm64 | 2.01× | 1.34× | 1.23× | 0.90× |
| Windows x86-64 | 2.14× | 1.37× | 1.50× | 0.94× |

Faster on one core on all three systems by more than 10%: `gauss` 7.65×, `floyd` 6.73×, `tokenize` 5.56×, `translit` 5.43×, `huffman` 4.86×, `catalan` 4.84×, `rle` 4.40×, `traffic` 3.85×, `bigmul` 3.75×, `soundex` 3.55×, `bfs` 3.47×, `brainf` 3.19×, `knapsack` 3.09×, `chacha20` 3.08×, `lcs` 2.81×, `url` 2.71×, `coins` 2.71×, `anagram` 2.65×, `histeq` 2.62×, `wordfreq` 2.58×, `vm` 2.53×, `heat` 2.44×, `radix` 2.43×, `lz77` 2.41×, `scale` 2.40×, `rotate` 2.34×, `rangemin` 2.32×, `select` 2.31×, `utf8` 2.19×, `http_parse` 2.16×, `roman` 2.09×, `ising` 2.06×, `markdown` 2.03×, `records` 2.01×, `filters` 1.98×, `aho` 1.97×, `lru` 1.96×, `bwt` 1.94×, `tsp` 1.86×, `expr` 1.82×, `base32` 1.80×, `levenshtein` 1.79×, `shuffle` 1.79×, `flood` 1.78×, `topo` 1.78×, `csv` 1.76×, `kmp` 1.73×, `sum_of_squares` 1.68×, `regex` 1.66×, `lisp` 1.66×, `fft` 1.62×, `sieve` 1.61×, `qoi` 1.60×, `totient` 1.59×, `diff` 1.52×, `xmltags` 1.49×, `numparse` 1.47×, `paths` 1.46×, `varint` 1.40×, `zalgo` 1.39×, `semver` 1.37×, `polyeval` 1.36×, `life` 1.34×, `md5` 1.30×, `sha1` 1.26×, `hashmap` 1.26×, `lzw` 1.26×, `maze` 1.23×, `bellman` 1.15× (times faster, geometric mean of the three).
Slower on all three by more than 10%: none. `fenwick` is slower than in 0.4.3 on AMD Zen 4 and Zen 5 machines, by up to 75% (a known gap, in [docs/gaps.md](docs/gaps.md)), and faster on the others. The Windows machine of this run is an Intel one, where 0.4.3's was an AMD Zen 5, so the Windows comparison is across two kinds of processor.

The held-out set on 0.4.4, on a dedicated AWS c7a.4xlarge (AMD EPYC 9R14, 16 cores; nightly built from 251598c; at least 10 rounds a program; run [50450576988](https://github.com/mimiccodes/mimic/actions/runs/50450576988)): Mimic on one core against C, geometric mean 1.30× (median-based 1.30×, 95% CI 1.30–1.30×). The slowest: `polynomial` 2.40×, `rle` 2.36×, `brackets` 2.24×, `bfsgrid` 2.20×, `csvsum` 2.05×.

**Linux x86-64** (AMD EPYC 9V74 80-Core Processor, Linux 7.0.0-1020-azure, 4 cores, load average 1.3 at the end)

| Benchmark | C | Rust | Mimic, 1 core | Rust + Rayon, all cores | Mimic, all cores |
|---|---|---|---|---|---|
| adler32 | 0.029 s | 0.030 s (1.02×) | 0.039 s (1.35×) | — | 0.039 s (1.34×) |
| aho | 0.024 s | 0.024 s (0.98×) | 0.098 s (4.05×) | — | 0.065 s (2.68×) |
| anagram | 0.063 s | 0.056 s (0.89×) | 0.072 s (1.13×) | — | 0.055 s (0.86×) |
| base32 | 0.013 s | 0.022 s (1.73×) | 0.021 s (1.70×) | — | 0.012 s (0.94×) |
| base64 | 0.018 s | 0.019 s (1.06×) | 0.042 s (2.32×) | — | 0.028 s (1.53×) |
| bellman | 0.016 s | 0.020 s (1.22×) | 0.064 s (3.87×) | — | 0.038 s (2.32×) |
| bfs | 0.024 s | 0.032 s (1.32×) | 0.048 s (1.97×) | — | 0.031 s (1.28×) |
| bigfact | 0.178 s | 0.169 s (0.95×) | 0.157 s (0.88×) | — | 0.157 s (0.88×) |
| bigmul | 0.147 s | 0.147 s (1.00×) | 0.132 s (0.90×) | — | 0.068 s (0.46×) |
| bipartite | 0.019 s | 0.064 s (3.41×) | 0.037 s (1.98×) | — | 0.029 s (1.52×) |
| bitpack | 0.050 s | 0.046 s (0.92×) | 0.033 s (0.66×) | — | 0.022 s (0.44×) |
| bitset | 0.025 s | 0.025 s (1.00×) | 0.021 s (0.82×) | — | 0.011 s (0.43×) |
| blackscholes | 1.060 s | 0.647 s (0.61×) | 1.088 s (1.03×) | — | 0.396 s (0.37×) |
| bloom | 0.036 s | 0.037 s (1.03×) | 0.062 s (1.71×) | — | 0.054 s (1.49×) |
| brainf | 0.021 s | 0.016 s (0.75×) | 0.018 s (0.86×) | — | 0.018 s (0.86×) |
| bsearch | 0.702 s | 0.564 s (0.80×) | 0.439 s (0.63×) | — | 0.156 s (0.22×) |
| bwt | 0.143 s | 0.048 s (0.34×) | 0.120 s (0.84×) | — | 0.047 s (0.33×) |
| catalan | 0.091 s | 0.244 s (2.68×) | 0.076 s (0.83×) | — | 0.110 s (1.21×) |
| chacha20 | 0.019 s | 0.023 s (1.20×) | 0.046 s (2.44×) | — | 0.021 s (1.13×) |
| coins | 0.139 s | 0.139 s (1.00×) | 0.132 s (0.95×) | — | 0.133 s (0.96×) |
| collatz | 0.390 s | 0.383 s (0.98×) | 0.331 s (0.85×) | — | 0.119 s (0.31×) |
| components | 0.016 s | 0.030 s (1.89×) | 0.018 s (1.13×) | — | 0.017 s (1.08×) |
| coprime | 0.366 s | 0.371 s (1.01×) | 0.357 s (0.97×) | — | 0.127 s (0.35×) |
| crc32 | 0.024 s | 0.024 s (1.01×) | 0.025 s (1.03×) | — | 0.024 s (1.01×) |
| crc64 | 0.024 s | 0.024 s (1.01×) | 0.022 s (0.92×) | — | 0.021 s (0.90×) |
| csv | 0.058 s | 0.049 s (0.85×) | 0.123 s (2.11×) | — | 0.076 s (1.30×) |
| dct | 0.152 s | 0.178 s (1.17×) | 0.311 s (2.05×) | — | 0.169 s (1.12×) |
| diff | 0.042 s | 0.052 s (1.24×) | 0.077 s (1.83×) | — | 0.036 s (0.85×) |
| dither | 0.153 s | 0.096 s (0.63×) | 0.237 s (1.55×) | — | 0.074 s (0.48×) |
| expr | 0.110 s | 0.074 s (0.67×) | 0.158 s (1.43×) | — | 0.075 s (0.68×) |
| fenwick | 0.097 s | 0.094 s (0.97×) | 0.098 s (1.01×) | — | 0.073 s (0.75×) |
| fft | 0.232 s | 0.236 s (1.02×) | 0.881 s (3.79×) | — | 0.361 s (1.55×) |
| fib | 0.091 s | 0.104 s (1.15×) | 0.087 s (0.96×) | 0.038 s (0.42×) | 0.037 s (0.41×) |
| fibmod | 0.295 s | 0.294 s (1.00×) | 0.231 s (0.78×) | — | 0.068 s (0.23×) |
| filters | 0.184 s | 0.133 s (0.72×) | 0.154 s (0.84×) | 0.132 s (0.72×) | 0.068 s (0.37×) |
| flood | 0.105 s | 0.108 s (1.03×) | 0.104 s (0.99×) | — | 0.102 s (0.97×) |
| floyd | 0.219 s | 0.077 s (0.35×) | 0.123 s (0.56×) | — | 0.081 s (0.37×) |
| fnv1a | 0.014 s | 0.014 s (0.99×) | 0.015 s (1.09×) | — | 0.015 s (1.06×) |
| gauss | 0.127 s | 0.128 s (1.01×) | 0.087 s (0.69×) | — | 0.063 s (0.50×) |
| gridcheck | 0.230 s | 0.200 s (0.87×) | 0.132 s (0.57×) | — | 0.132 s (0.57×) |
| hashmap | 0.099 s | 0.100 s (1.01×) | 0.100 s (1.00×) | — | 0.060 s (0.61×) |
| heap | 0.113 s | 0.125 s (1.10×) | 0.111 s (0.98×) | — | 0.107 s (0.95×) |
| heat | 0.205 s | 0.451 s (2.20×) | 0.822 s (4.01×) | — | 0.426 s (2.08×) |
| histeq | 0.068 s | 0.060 s (0.89×) | 0.098 s (1.44×) | — | 0.054 s (0.79×) |
| http | 0.276 s | 0.510 s (1.85×) | 0.376 s (1.36×) | — | 0.308 s (1.12×) |
| http_echo | 0.398 s | 0.702 s (1.76×) | 0.482 s (1.21×) | — | 0.453 s (1.14×) |
| http_parse | 0.056 s | 0.055 s (0.98×) | 0.103 s (1.84×) | — | 0.088 s (1.56×) |
| http_route | 0.379 s | 0.605 s (1.59×) | 0.488 s (1.29×) | — | 0.441 s (1.16×) |
| huffman | 0.004 s | 0.004 s (1.07×) | 0.011 s (2.97×) | — | 0.012 s (3.14×) |
| hull | 0.395 s | 0.110 s (0.28×) | 0.113 s (0.29×) | — | 0.096 s (0.24×) |
| ini | 0.052 s | 0.078 s (1.49×) | 0.195 s (3.72×) | — | 0.139 s (2.65×) |
| integral | 0.166 s | 0.175 s (1.06×) | 0.443 s (2.67×) | — | 0.174 s (1.05×) |
| intervals | 0.265 s | 0.093 s (0.35×) | 0.040 s (0.15×) | — | 0.026 s (0.10×) |
| ising | 0.161 s | 0.148 s (0.92×) | 0.129 s (0.80×) | — | 0.069 s (0.43×) |
| json | 0.238 s | 0.218 s (0.92×) | 0.161 s (0.68×) | — | 0.148 s (0.62×) |
| kmeans | 0.652 s | 0.653 s (1.00×) | 0.661 s (1.01×) | — | 0.345 s (0.53×) |
| kmp | 0.083 s | 0.054 s (0.65×) | 0.114 s (1.38×) | — | 0.076 s (0.92×) |
| knapsack | 0.105 s | 0.105 s (1.00×) | 0.054 s (0.51×) | — | 0.077 s (0.73×) |
| knight | 0.365 s | 0.555 s (1.52×) | 0.725 s (1.99×) | — | 0.349 s (0.96×) |
| langton | 0.173 s | 0.165 s (0.95×) | 0.174 s (1.00×) | — | 0.173 s (1.00×) |
| lcs | 0.242 s | 0.235 s (0.97×) | 0.322 s (1.33×) | — | 0.322 s (1.33×) |
| levenshtein | 0.109 s | 0.055 s (0.50×) | 0.104 s (0.95×) | — | 0.086 s (0.79×) |
| life | 0.548 s | 0.790 s (1.44×) | 1.548 s (2.82×) | — | 0.609 s (1.11×) |
| lis | 0.204 s | 0.188 s (0.92×) | 0.098 s (0.48×) | — | 0.098 s (0.48×) |
| lisp | 0.138 s | 0.110 s (0.80×) | 0.193 s (1.40×) | — | 0.093 s (0.67×) |
| lru | 0.026 s | 0.028 s (1.09×) | 0.034 s (1.32×) | — | 0.034 s (1.32×) |
| lz77 | 0.002 s | 0.003 s (1.11×) | 0.008 s (3.27×) | — | 0.008 s (3.21×) |
| lzw | 0.043 s | 0.043 s (1.01×) | 0.050 s (1.17×) | — | 0.044 s (1.02×) |
| manacher | 0.040 s | 0.041 s (1.02×) | 0.030 s (0.74×) | — | 0.028 s (0.70×) |
| mandelbrot | 0.490 s | 0.570 s (1.16×) | 0.137 s (0.28×) | 0.154 s (0.31×) | 0.051 s (0.10×) |
| mapcount | 0.044 s | 0.062 s (1.43×) | 0.066 s (1.51×) | — | 0.069 s (1.59×) |
| markdown | 0.093 s | 0.153 s (1.65×) | 0.318 s (3.42×) | — | 0.168 s (1.81×) |
| matchain | 0.023 s | 0.025 s (1.09×) | 0.060 s (2.61×) | — | 0.043 s (1.85×) |
| matmul | 0.159 s | 0.160 s (1.00×) | 0.050 s (0.32×) | 0.359 s (2.26×) | 0.029 s (0.18×) |
| maze | 0.013 s | 0.018 s (1.41×) | 0.017 s (1.31×) | — | 0.016 s (1.25×) |
| md5 | 0.023 s | 0.023 s (0.97×) | 0.024 s (1.00×) | — | 0.022 s (0.93×) |
| millerrabin | 0.507 s | 0.584 s (1.15×) | 0.852 s (1.68×) | — | 0.245 s (0.48×) |
| montecarlo | 0.123 s | 0.125 s (1.01×) | 0.124 s (1.00×) | — | 0.059 s (0.48×) |
| mst | 0.159 s | 0.054 s (0.34×) | 0.054 s (0.34×) | — | 0.048 s (0.30×) |
| murmur3 | 0.007 s | 0.007 s (1.03×) | 0.009 s (1.38×) | — | 0.009 s (1.28×) |
| nbody | 0.088 s | 0.094 s (1.06×) | 0.054 s (0.61×) | — | 0.054 s (0.62×) |
| nqueens | 0.956 s | 0.958 s (1.00×) | 1.127 s (1.18×) | — | 0.360 s (0.38×) |
| numparse | 0.170 s | 0.264 s (1.55×) | 0.252 s (1.48×) | — | 0.172 s (1.01×) |
| pagerank | 0.100 s | 0.047 s (0.47×) | 0.112 s (1.12×) | — | 0.086 s (0.86×) |
| partitions | 0.094 s | 0.087 s (0.93×) | 0.089 s (0.95×) | — | 0.089 s (0.95×) |
| paths | 0.051 s | 0.058 s (1.15×) | 0.065 s (1.28×) | 0.035 s (0.68×) | 0.066 s (1.29×) |
| pip | 0.320 s | 0.531 s (1.66×) | 0.460 s (1.44×) | — | 0.224 s (0.70×) |
| polyeval | 0.124 s | 0.122 s (0.99×) | 0.123 s (1.00×) | — | 0.052 s (0.42×) |
| prefix_sum | 0.362 s | 0.398 s (1.10×) | 0.085 s (0.24×) | 0.219 s (0.60×) | 0.082 s (0.23×) |
| qoi | 0.022 s | 0.030 s (1.34×) | 0.066 s (2.98×) | 0.024 s (1.08×) | 0.051 s (2.31×) |
| radix | 0.113 s | 0.116 s (1.02×) | 0.106 s (0.94×) | — | 0.091 s (0.80×) |
| randwalk | 0.107 s | 0.107 s (1.00×) | 0.150 s (1.40×) | — | 0.071 s (0.66×) |
| rangemin | 0.368 s | 0.375 s (1.02×) | 0.405 s (1.10×) | — | 0.176 s (0.48×) |
| records | 0.022 s | 0.097 s (4.43×) | 0.033 s (1.52×) | 0.057 s (2.64×) | 0.020 s (0.93×) |
| regex | 0.042 s | 0.046 s (1.09×) | 0.059 s (1.41×) | — | 0.031 s (0.74×) |
| rle | 0.021 s | 0.020 s (0.94×) | 0.053 s (2.54×) | — | 0.049 s (2.35×) |
| roman | 0.057 s | 0.143 s (2.50×) | 0.157 s (2.73×) | — | 0.071 s (1.24×) |
| rotate | 0.203 s | 0.284 s (1.40×) | 0.235 s (1.16×) | — | 0.137 s (0.67×) |
| rule110 | 0.278 s | 0.487 s (1.75×) | 1.640 s (5.91×) | — | 0.864 s (3.11×) |
| sandpile | 0.168 s | 0.662 s (3.93×) | 0.564 s (3.35×) | — | 0.563 s (3.35×) |
| scale | 0.178 s | 0.410 s (2.30×) | 0.214 s (1.20×) | 0.288 s (1.62×) | 0.099 s (0.55×) |
| segments | 0.088 s | 0.091 s (1.03×) | 0.116 s (1.32×) | — | 0.059 s (0.67×) |
| select | 0.753 s | 1.044 s (1.39×) | 0.563 s (0.75×) | — | 0.360 s (0.48×) |
| semver | 0.261 s | 0.269 s (1.03×) | 0.363 s (1.39×) | — | 0.185 s (0.71×) |
| sha1 | 0.011 s | 0.012 s (1.08×) | 0.022 s (1.96×) | — | 0.021 s (1.89×) |
| sha256 | 0.009 s | 0.009 s (1.09×) | 0.016 s (1.88×) | — | 0.016 s (1.88×) |
| shuffle | 0.157 s | 0.165 s (1.05×) | 0.159 s (1.01×) | — | 0.162 s (1.03×) |
| sieve | 0.143 s | 0.159 s (1.11×) | 0.357 s (2.50×) | — | 0.177 s (1.24×) |
| siphash | 0.032 s | 0.032 s (1.00×) | 0.012 s (0.37×) | — | 0.007 s (0.22×) |
| sort | 0.708 s | 0.195 s (0.28×) | 0.110 s (0.16×) | 0.119 s (0.17×) | 0.073 s (0.10×) |
| soundex | 0.208 s | 0.140 s (0.67×) | 0.223 s (1.07×) | — | 0.110 s (0.53×) |
| sudoku | 0.203 s | 0.249 s (1.23×) | 0.589 s (2.90×) | — | 0.381 s (1.87×) |
| sum_of_squares | 0.014 s | 0.037 s (2.64×) | 0.011 s (0.76×) | 0.022 s (1.54×) | 0.006 s (0.42×) |
| template | 0.081 s | 0.124 s (1.54×) | 0.214 s (2.66×) | — | 0.136 s (1.68×) |
| tokenize | 0.029 s | 0.026 s (0.90×) | 0.035 s (1.20×) | — | 0.020 s (0.68×) |
| topo | 0.024 s | 0.047 s (1.92×) | 0.065 s (2.69×) | — | 0.039 s (1.61×) |
| totient | 0.187 s | 0.191 s (1.02×) | 0.173 s (0.93×) | — | 0.172 s (0.92×) |
| traffic | 0.129 s | 0.740 s (5.74×) | 0.375 s (2.91×) | — | 0.213 s (1.65×) |
| translit | 0.023 s | 0.028 s (1.23×) | 0.058 s (2.55×) | — | 0.057 s (2.47×) |
| tree | 0.449 s | 0.641 s (1.43×) | 0.158 s (0.35×) | 0.403 s (0.90×) | 0.092 s (0.20×) |
| trie | 0.040 s | 0.031 s (0.78×) | 0.043 s (1.08×) | — | 0.030 s (0.75×) |
| tsp | 0.180 s | 0.255 s (1.41×) | 0.484 s (2.69×) | — | 0.217 s (1.21×) |
| ui | — | — | 0.062 s | — | 0.046 s |
| url | 0.072 s | 0.078 s (1.09×) | 0.216 s (3.02×) | — | 0.103 s (1.45×) |
| utf8 | 0.050 s | 0.059 s (1.19×) | 0.072 s (1.46×) | — | 0.026 s (0.53×) |
| varint | 0.059 s | 0.070 s (1.18×) | 0.100 s (1.69×) | — | 0.092 s (1.55×) |
| vm | 0.014 s | 0.019 s (1.29×) | 0.021 s (1.47×) | — | 0.021 s (1.48×) |
| wordfreq | 0.135 s | 0.049 s (0.36×) | 0.132 s (0.98×) | — | 0.106 s (0.79×) |
| wordwrap | 0.036 s | 0.174 s (4.89×) | 0.174 s (4.91×) | — | 0.141 s (3.96×) |
| xmltags | 0.050 s | 0.045 s (0.89×) | 0.169 s (3.37×) | — | 0.110 s (2.18×) |
| xxhash32 | 0.005 s | 0.006 s (1.03×) | 0.009 s (1.68×) | — | 0.009 s (1.60×) |
| xxhash64 | 0.005 s | 0.006 s (1.17×) | 0.005 s (1.10×) | — | 0.005 s (1.04×) |
| zalgo | 0.027 s | 0.032 s (1.18×) | 0.022 s (0.79×) | — | 0.019 s (0.69×) |

| Benchmark | Limited by | C | Rust | Mimic, 1 core | Rust + Rayon, all cores | Mimic, all cores |
|---|---|---|---|---|---|---|
| mandelbrot | compute | 6% | 5% | 21% | 10% | 29% |
| matmul | compute | 23% | 23% | 73% | 5% | 63% |
| prefix_sum | memory | 7% | 6% | 30% | 10% | 26% |

How this was measured: 2026-12-19 17:49 UTC, a GitHub-hosted runner (shared), AMD EPYC 9V74 80-Core Processor, 4 cores, 15.6 GB of memory, Linux 7.0.0-1020-azure (#21~24.04.2-Ubuntu SMP PREEMPT Tue Nov 10 01:36:36 UTC 2026); commit 15be01a3c42a, mimic 0.4.4 (15be01a3c, LLVM 23.1.4); C: clang version 23.1.4, -O3 -march=native; Rust: rustc 1.100.1 (20ddd0171 2026-11-25), -C opt-level=3 -C target-cpu=native; best of 5 runs after a warm-up; Python 3.12.3 for the runner.

**macOS arm64** (Apple M1 (Virtual), Darwin 24.6.0, 3 cores, load average 2.2 at the end)

| Benchmark | C | Rust | Mimic, 1 core | Rust + Rayon, all cores | Mimic, all cores |
|---|---|---|---|---|---|
| adler32 | 0.031 s | 0.031 s (1.03×) | 0.082 s (2.68×) | — | 0.059 s (1.95×) |
| aho | 0.021 s | 0.021 s (1.00×) | 0.087 s (4.10×) | — | 0.073 s (3.43×) |
| anagram | 0.037 s | 0.037 s (1.01×) | 0.057 s (1.55×) | — | 0.042 s (1.13×) |
| base32 | 0.013 s | 0.019 s (1.52×) | 0.021 s (1.66×) | — | 0.010 s (0.77×) |
| base64 | 0.011 s | 0.012 s (1.07×) | 0.042 s (3.77×) | — | 0.021 s (1.90×) |
| bellman | 0.016 s | 0.019 s (1.21×) | 0.044 s (2.81×) | — | 0.020 s (1.29×) |
| bfs | 0.013 s | 0.019 s (1.48×) | 0.032 s (2.51×) | — | 0.026 s (2.02×) |
| bigfact | 0.278 s | 0.301 s (1.08×) | 0.476 s (1.71×) | — | 0.471 s (1.70×) |
| bigmul | 0.323 s | 0.319 s (0.99×) | 0.329 s (1.02×) | — | 0.141 s (0.44×) |
| bipartite | 0.013 s | 0.038 s (2.83×) | 0.033 s (2.49×) | — | 0.021 s (1.58×) |
| bitpack | 0.030 s | 0.029 s (0.99×) | 0.050 s (1.68×) | — | 0.019 s (0.64×) |
| bitset | 0.040 s | 0.042 s (1.04×) | 0.047 s (1.18×) | — | 0.026 s (0.66×) |
| blackscholes | 0.595 s | 0.657 s (1.10×) | 0.874 s (1.47×) | — | 0.396 s (0.67×) |
| bloom | 0.044 s | 0.050 s (1.15×) | 0.120 s (2.75×) | — | 0.148 s (3.36×) |
| brainf | 0.022 s | 0.026 s (1.18×) | 0.028 s (1.29×) | — | 0.028 s (1.26×) |
| bsearch | 0.572 s | 0.463 s (0.81×) | 0.478 s (0.84×) | — | 0.123 s (0.22×) |
| bwt | 0.144 s | 0.044 s (0.30×) | 0.104 s (0.72×) | — | 0.045 s (0.31×) |
| catalan | 0.195 s | 0.208 s (1.06×) | 0.123 s (0.63×) | — | 0.150 s (0.77×) |
| chacha20 | 0.017 s | 0.024 s (1.38×) | 0.050 s (2.93×) | — | 0.029 s (1.68×) |
| coins | 0.137 s | 0.143 s (1.04×) | 0.146 s (1.07×) | — | 0.160 s (1.17×) |
| collatz | 0.454 s | 0.463 s (1.02×) | 0.468 s (1.03×) | — | 0.188 s (0.42×) |
| components | 0.018 s | 0.019 s (1.04×) | 0.021 s (1.13×) | — | 0.019 s (1.06×) |
| coprime | 0.371 s | 0.348 s (0.94×) | 0.423 s (1.14×) | — | 0.165 s (0.44×) |
| crc32 | 0.028 s | 0.029 s (1.02×) | 0.033 s (1.16×) | — | 0.030 s (1.07×) |
| crc64 | 0.027 s | 0.029 s (1.09×) | 0.027 s (1.01×) | — | 0.026 s (0.97×) |
| csv | 0.079 s | 0.053 s (0.66×) | 0.143 s (1.81×) | — | 0.071 s (0.89×) |
| dct | 0.147 s | 0.182 s (1.24×) | 0.270 s (1.84×) | — | 0.102 s (0.69×) |
| diff | 0.044 s | 0.061 s (1.41×) | 0.090 s (2.06×) | — | 0.034 s (0.79×) |
| dither | 0.155 s | 0.155 s (1.00×) | 0.252 s (1.62×) | — | 0.105 s (0.67×) |
| expr | 0.100 s | 0.092 s (0.91×) | 0.193 s (1.92×) | — | 0.085 s (0.85×) |
| fenwick | 0.073 s | 0.078 s (1.07×) | 0.077 s (1.05×) | — | 0.062 s (0.84×) |
| fft | 0.165 s | 0.183 s (1.11×) | 0.424 s (2.58×) | — | 0.249 s (1.51×) |
| fib | 0.123 s | 0.127 s (1.04×) | 0.158 s (1.29×) | 0.045 s (0.37×) | 0.054 s (0.44×) |
| fibmod | 0.304 s | 0.297 s (0.98×) | 0.223 s (0.74×) | — | 0.081 s (0.27×) |
| filters | 0.179 s | 0.183 s (1.02×) | 0.119 s (0.66×) | 0.108 s (0.60×) | 0.051 s (0.29×) |
| flood | 0.081 s | 0.085 s (1.05×) | 0.092 s (1.14×) | — | 0.088 s (1.08×) |
| floyd | 0.341 s | 0.164 s (0.48×) | 0.123 s (0.36×) | — | 0.073 s (0.21×) |
| fnv1a | 0.017 s | 0.018 s (1.07×) | 0.024 s (1.46×) | — | 0.019 s (1.17×) |
| gauss | 0.191 s | 0.192 s (1.00×) | 0.232 s (1.21×) | — | 0.104 s (0.54×) |
| gridcheck | 0.113 s | 0.111 s (0.98×) | 0.096 s (0.85×) | — | 0.101 s (0.90×) |
| hashmap | 0.061 s | 0.061 s (1.00×) | 0.089 s (1.45×) | — | 0.072 s (1.18×) |
| heap | 0.115 s | 0.158 s (1.37×) | 0.148 s (1.28×) | — | 0.153 s (1.33×) |
| heat | 0.484 s | 0.524 s (1.08×) | 0.743 s (1.53×) | — | 0.303 s (0.63×) |
| histeq | 0.116 s | 0.107 s (0.93×) | 0.109 s (0.94×) | — | 0.040 s (0.35×) |
| http | 0.224 s | 0.373 s (1.66×) | 0.412 s (1.84×) | — | 0.437 s (1.95×) |
| http_echo | 0.664 s | 0.661 s (1.00×) | 0.732 s (1.10×) | — | 0.780 s (1.17×) |
| http_parse | 0.085 s | 0.052 s (0.61×) | 0.133 s (1.57×) | — | 0.110 s (1.30×) |
| http_route | 0.610 s | 0.699 s (1.15×) | 0.627 s (1.03×) | — | 0.832 s (1.37×) |
| huffman | 0.007 s | 0.007 s (1.05×) | 0.015 s (2.19×) | — | 0.013 s (1.98×) |
| hull | 0.252 s | 0.097 s (0.38×) | 0.129 s (0.51×) | — | 0.105 s (0.42×) |
| ini | 0.083 s | 0.082 s (1.00×) | 0.233 s (2.82×) | — | 0.155 s (1.87×) |
| integral | 0.258 s | 0.240 s (0.93×) | 0.283 s (1.10×) | — | 0.173 s (0.67×) |
| intervals | 0.210 s | 0.072 s (0.34×) | 0.041 s (0.20×) | — | 0.037 s (0.18×) |
| ising | 0.168 s | 0.174 s (1.04×) | 0.095 s (0.57×) | — | 0.066 s (0.39×) |
| json | 0.251 s | 0.158 s (0.63×) | 0.212 s (0.85×) | — | 0.173 s (0.69×) |
| kmeans | 0.671 s | 0.490 s (0.73×) | 0.712 s (1.06×) | — | 0.452 s (0.67×) |
| kmp | 0.096 s | 0.089 s (0.93×) | 0.173 s (1.80×) | — | 0.111 s (1.15×) |
| knapsack | 0.095 s | 0.097 s (1.02×) | 0.106 s (1.11×) | — | 0.094 s (0.99×) |
| knight | 0.326 s | 0.554 s (1.70×) | 0.884 s (2.71×) | — | 0.405 s (1.24×) |
| langton | 0.132 s | 0.139 s (1.05×) | 0.271 s (2.05×) | — | 0.277 s (2.09×) |
| lcs | 0.828 s | 0.812 s (0.98×) | 0.345 s (0.42×) | — | 0.345 s (0.42×) |
| levenshtein | 0.055 s | 0.069 s (1.26×) | 0.171 s (3.11×) | — | 0.147 s (2.66×) |
| life | 0.558 s | 0.827 s (1.48×) | 1.284 s (2.30×) | — | 0.692 s (1.24×) |
| lis | 0.187 s | 0.093 s (0.50×) | 0.102 s (0.55×) | — | 0.102 s (0.55×) |
| lisp | 0.129 s | 0.105 s (0.81×) | 0.214 s (1.66×) | — | 0.107 s (0.83×) |
| lru | 0.028 s | 0.030 s (1.08×) | 0.036 s (1.30×) | — | 0.037 s (1.34×) |
| lz77 | 0.004 s | 0.004 s (1.11×) | 0.007 s (1.91×) | — | 0.007 s (1.72×) |
| lzw | 0.045 s | 0.044 s (0.96×) | 0.062 s (1.37×) | — | 0.050 s (1.11×) |
| manacher | 0.036 s | 0.040 s (1.11×) | 0.035 s (0.98×) | — | 0.033 s (0.92×) |
| mandelbrot | 0.680 s | 0.709 s (1.04×) | 0.427 s (0.63×) | 0.262 s (0.38×) | 0.146 s (0.21×) |
| mapcount | 0.036 s | 0.075 s (2.08×) | 0.071 s (1.96×) | — | 0.075 s (2.07×) |
| markdown | 0.122 s | 0.174 s (1.42×) | 0.366 s (2.99×) | — | 0.208 s (1.70×) |
| matchain | 0.021 s | 0.023 s (1.07×) | 0.049 s (2.31×) | — | 0.058 s (2.71×) |
| matmul | 0.201 s | 0.206 s (1.02×) | 0.041 s (0.20×) | 0.350 s (1.74×) | 0.040 s (0.20×) |
| maze | 0.012 s | 0.021 s (1.73×) | 0.016 s (1.37×) | — | 0.017 s (1.41×) |
| md5 | 0.037 s | 0.032 s (0.87×) | 0.031 s (0.85×) | — | 0.028 s (0.75×) |
| millerrabin | 0.496 s | 0.528 s (1.06×) | 1.232 s (2.48×) | — | 0.507 s (1.02×) |
| montecarlo | 0.307 s | 0.236 s (0.77×) | 0.322 s (1.05×) | — | 0.138 s (0.45×) |
| mst | 0.132 s | 0.051 s (0.38×) | 0.054 s (0.41×) | — | 0.053 s (0.40×) |
| murmur3 | 0.009 s | 0.010 s (1.06×) | 0.016 s (1.67×) | — | 0.015 s (1.62×) |
| nbody | 0.043 s | 0.055 s (1.27×) | 0.043 s (0.99×) | — | 0.043 s (1.00×) |
| nqueens | 1.030 s | 1.034 s (1.00×) | 1.103 s (1.07×) | — | 0.418 s (0.41×) |
| numparse | 0.186 s | 0.218 s (1.17×) | 0.277 s (1.49×) | — | 0.187 s (1.01×) |
| pagerank | 0.086 s | 0.039 s (0.46×) | 0.075 s (0.88×) | — | 0.063 s (0.74×) |
| partitions | 0.063 s | 0.058 s (0.92×) | 0.062 s (0.99×) | — | 0.063 s (0.99×) |
| paths | 0.046 s | 0.050 s (1.08×) | 0.061 s (1.33×) | 0.033 s (0.73×) | 0.062 s (1.36×) |
| pip | 0.405 s | 0.534 s (1.32×) | 0.628 s (1.55×) | — | 0.250 s (0.62×) |
| polyeval | 0.111 s | 0.121 s (1.09×) | 0.113 s (1.02×) | — | 0.048 s (0.43×) |
| prefix_sum | 0.132 s | 0.253 s (1.91×) | 0.127 s (0.96×) | 0.110 s (0.84×) | 0.102 s (0.77×) |
| qoi | 0.023 s | 0.028 s (1.20×) | 0.062 s (2.69×) | 0.017 s (0.75×) | 0.047 s (2.03×) |
| radix | 0.074 s | 0.085 s (1.15×) | 0.137 s (1.85×) | — | 0.122 s (1.64×) |
| randwalk | 0.266 s | 0.267 s (1.00×) | 0.204 s (0.77×) | — | 0.092 s (0.34×) |
| rangemin | 0.191 s | 0.199 s (1.04×) | 0.229 s (1.20×) | — | 0.119 s (0.62×) |
| records | 0.015 s | 0.040 s (2.71×) | 0.028 s (1.86×) | 0.036 s (2.40×) | 0.023 s (1.53×) |
| regex | 0.064 s | 0.066 s (1.03×) | 0.083 s (1.29×) | — | 0.041 s (0.63×) |
| rle | 0.024 s | 0.020 s (0.82×) | 0.052 s (2.14×) | — | 0.045 s (1.87×) |
| roman | 0.062 s | 0.119 s (1.93×) | 0.153 s (2.48×) | — | 0.076 s (1.23×) |
| rotate | 0.231 s | 0.384 s (1.67×) | 0.321 s (1.39×) | — | 0.167 s (0.72×) |
| rule110 | 0.433 s | 0.498 s (1.15×) | 0.713 s (1.65×) | — | 0.573 s (1.32×) |
| sandpile | 0.524 s | 0.660 s (1.26×) | 0.597 s (1.14×) | — | 0.598 s (1.14×) |
| scale | 0.174 s | 0.283 s (1.63×) | 0.165 s (0.95×) | 0.179 s (1.03×) | 0.077 s (0.45×) |
| segments | 0.108 s | 0.167 s (1.55×) | 0.101 s (0.94×) | — | 0.048 s (0.45×) |
| select | 0.721 s | 0.775 s (1.07×) | 0.626 s (0.87×) | — | 0.401 s (0.56×) |
| semver | 0.268 s | 0.238 s (0.89×) | 0.413 s (1.54×) | — | 0.212 s (0.79×) |
| sha1 | 0.023 s | 0.024 s (1.04×) | 0.032 s (1.35×) | — | 0.030 s (1.28×) |
| sha256 | 0.015 s | 0.016 s (1.06×) | 0.019 s (1.25×) | — | 0.019 s (1.24×) |
| shuffle | 0.091 s | 0.097 s (1.07×) | 0.118 s (1.30×) | — | 0.125 s (1.38×) |
| sieve | 0.197 s | 0.242 s (1.23×) | 0.645 s (3.27×) | — | 0.293 s (1.49×) |
| siphash | 0.037 s | 0.036 s (0.99×) | 0.043 s (1.16×) | — | 0.022 s (0.59×) |
| sort | 1.030 s | 0.160 s (0.16×) | 0.098 s (0.10×) | 0.141 s (0.14×) | 0.087 s (0.08×) |
| soundex | 0.191 s | 0.156 s (0.82×) | 0.227 s (1.19×) | — | 0.120 s (0.63×) |
| sudoku | 0.269 s | 0.253 s (0.94×) | 0.901 s (3.35×) | — | 0.613 s (2.28×) |
| sum_of_squares | 0.030 s | 0.045 s (1.51×) | 0.019 s (0.63×) | 0.034 s (1.12×) | 0.011 s (0.35×) |
| template | 0.103 s | 0.161 s (1.56×) | 0.266 s (2.58×) | — | 0.205 s (1.99×) |
| tokenize | 0.039 s | 0.032 s (0.82×) | 0.042 s (1.05×) | — | 0.023 s (0.57×) |
| topo | 0.021 s | 0.037 s (1.79×) | 0.045 s (2.16×) | — | 0.037 s (1.75×) |
| totient | 0.163 s | 0.163 s (1.00×) | 0.184 s (1.13×) | — | 0.189 s (1.16×) |
| traffic | 0.254 s | 0.297 s (1.17×) | 0.291 s (1.14×) | — | 0.253 s (1.00×) |
| translit | 0.023 s | 0.031 s (1.34×) | 0.045 s (1.93×) | — | 0.042 s (1.82×) |
| tree | 0.314 s | 0.346 s (1.10×) | 0.163 s (0.52×) | 0.250 s (0.80×) | 0.106 s (0.34×) |
| trie | 0.026 s | 0.034 s (1.29×) | 0.038 s (1.44×) | — | 0.037 s (1.40×) |
| tsp | 0.147 s | 0.279 s (1.90×) | 0.369 s (2.51×) | — | 0.157 s (1.07×) |
| ui | — | — | 0.076 s | — | 0.049 s |
| url | 0.106 s | 0.087 s (0.83×) | 0.267 s (2.52×) | — | 0.106 s (1.00×) |
| utf8 | 0.052 s | 0.062 s (1.19×) | 0.075 s (1.42×) | — | 0.030 s (0.57×) |
| varint | 0.043 s | 0.046 s (1.06×) | 0.092 s (2.13×) | — | 0.092 s (2.13×) |
| vm | 0.016 s | 0.019 s (1.20×) | 0.021 s (1.34×) | — | 0.022 s (1.40×) |
| wordfreq | 0.080 s | 0.046 s (0.57×) | 0.169 s (2.11×) | — | 0.126 s (1.57×) |
| wordwrap | 0.053 s | 0.135 s (2.52×) | 0.165 s (3.09×) | — | 0.130 s (2.44×) |
| xmltags | 0.074 s | 0.047 s (0.63×) | 0.208 s (2.81×) | — | 0.121 s (1.62×) |
| xxhash32 | 0.006 s | 0.007 s (1.18×) | 0.014 s (2.27×) | — | 0.010 s (1.64×) |
| xxhash64 | 0.006 s | 0.007 s (1.08×) | 0.010 s (1.55×) | — | 0.010 s (1.58×) |
| zalgo | 0.026 s | 0.032 s (1.23×) | 0.032 s (1.20×) | — | 0.029 s (1.12×) |

| Benchmark | Limited by | C | Rust | Mimic, 1 core | Rust + Rayon, all cores | Mimic, all cores |
|---|---|---|---|---|---|---|
| mandelbrot | compute | 5% | 5% | 8% | 6% | 11% |
| matmul | compute | 22% | 22% | 109% | 6% | 50% |
| prefix_sum | memory | 13% | 7% | 14% | 11% | 12% |

How this was measured: 2026-12-19 17:52 UTC, a GitHub-hosted runner (shared), Apple M1 (Virtual), 3 cores, 7.0 GB of memory, Darwin 24.6.0 (Darwin Kernel Version 24.6.0: Sun Oct 11 23:44:11 PDT 2026; root:xnu-11417.140.6); commit 15be01a3c42a, mimic 0.4.4 (15be01a3c, LLVM 23.1.4); C: clang version 23.1.4, -O3 -mcpu=native; Rust: rustc 1.100.1 (20ddd0171 2026-11-25), -C opt-level=3 -C target-cpu=native; best of 5 runs after a warm-up; Python 3.15.3 for the runner.

**Windows x86-64** (Intel64 Family 6 Model 207 Stepping 2, GenuineIntel, Windows 2025Server, 4 cores, load average 0.0 at the end)

| Benchmark | C | Rust | Mimic, 1 core | Rust + Rayon, all cores | Mimic, all cores |
|---|---|---|---|---|---|
| adler32 | 0.037 s | 0.037 s (0.99×) | 0.071 s (1.90×) | — | 0.068 s (1.84×) |
| aho | 0.037 s | 0.033 s (0.88×) | 0.121 s (3.26×) | — | 0.156 s (4.20×) |
| anagram | 0.068 s | 0.074 s (1.10×) | 0.106 s (1.56×) | — | 0.082 s (1.21×) |
| base32 | 0.018 s | 0.028 s (1.54×) | 0.030 s (1.61×) | — | 0.023 s (1.24×) |
| base64 | 0.022 s | 0.021 s (0.95×) | 0.092 s (4.16×) | — | 0.071 s (3.21×) |
| bellman | 0.024 s | 0.027 s (1.10×) | 0.076 s (3.11×) | — | 0.054 s (2.21×) |
| bfs | 0.031 s | 0.042 s (1.35×) | 0.064 s (2.06×) | — | 0.058 s (1.87×) |
| bigfact | 0.205 s | 0.207 s (1.01×) | 0.199 s (0.97×) | — | 0.200 s (0.97×) |
| bigmul | 0.199 s | 0.201 s (1.01×) | 0.204 s (1.02×) | — | 0.121 s (0.61×) |
| bipartite | 0.029 s | 0.066 s (2.29×) | 0.053 s (1.87×) | — | 0.039 s (1.37×) |
| bitpack | 0.049 s | 0.051 s (1.03×) | 0.076 s (1.54×) | — | 0.063 s (1.28×) |
| bitset | 0.037 s | 0.041 s (1.10×) | 0.039 s (1.04×) | — | 0.024 s (0.65×) |
| blackscholes | 1.363 s | 0.831 s (0.61×) | 1.459 s (1.07×) | — | 0.588 s (0.43×) |
| bloom | 0.077 s | 0.079 s (1.03×) | 0.071 s (0.92×) | — | 0.072 s (0.94×) |
| brainf | 0.031 s | 0.029 s (0.94×) | 0.031 s (1.02×) | — | 0.031 s (1.02×) |
| bsearch | 0.958 s | 0.800 s (0.84×) | 0.508 s (0.53×) | — | 0.218 s (0.23×) |
| bwt | 0.247 s | 0.099 s (0.40×) | 0.210 s (0.85×) | — | 0.075 s (0.30×) |
| catalan | 0.209 s | 0.270 s (1.29×) | 0.168 s (0.80×) | — | 0.261 s (1.25×) |
| chacha20 | 0.022 s | 0.028 s (1.26×) | 0.065 s (2.94×) | — | 0.039 s (1.78×) |
| coins | 0.128 s | 0.130 s (1.01×) | 0.186 s (1.45×) | — | 0.193 s (1.51×) |
| collatz | 0.578 s | 0.564 s (0.98×) | 0.333 s (0.58×) | — | 0.127 s (0.22×) |
| components | 0.025 s | 0.036 s (1.46×) | 0.029 s (1.17×) | — | 0.028 s (1.12×) |
| coprime | 0.565 s | 0.561 s (0.99×) | 0.614 s (1.09×) | — | 0.214 s (0.38×) |
| crc32 | 0.031 s | 0.031 s (1.01×) | 0.051 s (1.63×) | — | 0.048 s (1.55×) |
| crc64 | 0.031 s | 0.031 s (1.00×) | 0.032 s (1.03×) | — | 0.033 s (1.04×) |
| csv | 0.104 s | 0.076 s (0.73×) | 0.293 s (2.80×) | — | 0.166 s (1.59×) |
| dct | 0.165 s | 0.207 s (1.25×) | 0.423 s (2.56×) | — | 0.227 s (1.38×) |
| diff | 0.060 s | 0.122 s (2.02×) | 0.140 s (2.33×) | — | 0.055 s (0.91×) |
| dither | 0.190 s | 0.161 s (0.85×) | 0.335 s (1.76×) | — | 0.125 s (0.66×) |
| expr | 0.196 s | 0.133 s (0.68×) | 0.235 s (1.20×) | — | 0.123 s (0.63×) |
| fenwick | 0.082 s | 0.079 s (0.97×) | 0.101 s (1.24×) | — | 0.066 s (0.81×) |
| fft | 0.290 s | 0.279 s (0.96×) | 0.926 s (3.19×) | — | 0.327 s (1.13×) |
| fib | 0.127 s | 0.109 s (0.86×) | 0.122 s (0.96×) | 0.052 s (0.41×) | 0.053 s (0.41×) |
| fibmod | 0.345 s | 0.350 s (1.01×) | 0.282 s (0.82×) | — | 0.086 s (0.25×) |
| filters | 0.222 s | 0.196 s (0.88×) | 0.164 s (0.74×) | 0.151 s (0.68×) | 0.080 s (0.36×) |
| flood | 0.128 s | 0.163 s (1.27×) | 0.157 s (1.23×) | — | 0.149 s (1.16×) |
| floyd | 0.222 s | 0.169 s (0.76×) | 0.314 s (1.42×) | — | 0.191 s (0.86×) |
| fnv1a | 0.020 s | 0.021 s (1.01×) | 0.043 s (2.12×) | — | 0.040 s (1.98×) |
| gauss | 0.306 s | 0.309 s (1.01×) | 0.202 s (0.66×) | — | 0.146 s (0.48×) |
| gridcheck | 0.169 s | 0.131 s (0.77×) | 0.170 s (1.00×) | — | 0.170 s (1.00×) |
| hashmap | 0.089 s | 0.093 s (1.04×) | 0.110 s (1.24×) | — | 0.087 s (0.99×) |
| heap | 0.125 s | 0.160 s (1.28×) | 0.144 s (1.15×) | — | 0.140 s (1.12×) |
| heat | 0.246 s | 0.577 s (2.34×) | 0.999 s (4.06×) | — | 0.532 s (2.16×) |
| histeq | 0.100 s | 0.098 s (0.98×) | 0.155 s (1.55×) | — | 0.083 s (0.83×) |
| http | — | 0.920 s | 0.923 s | — | 0.737 s |
| http_echo | — | 1.315 s | 1.318 s | — | 1.119 s |
| http_parse | 0.161 s | 0.071 s (0.44×) | 0.254 s (1.58×) | — | 0.214 s (1.33×) |
| http_route | — | 1.097 s | 1.272 s | — | 1.054 s |
| huffman | 0.010 s | 0.010 s (1.04×) | 0.020 s (2.07×) | — | 0.022 s (2.25×) |
| hull | 0.450 s | 0.137 s (0.31×) | 0.216 s (0.48×) | — | 0.167 s (0.37×) |
| ini | 0.123 s | 0.133 s (1.08×) | 0.405 s (3.30×) | — | 0.256 s (2.08×) |
| integral | 0.198 s | 0.206 s (1.04×) | 0.411 s (2.08×) | — | 0.210 s (1.06×) |
| intervals | 0.373 s | 0.120 s (0.32×) | 0.127 s (0.34×) | — | 0.074 s (0.20×) |
| ising | 0.188 s | 0.189 s (1.01×) | 0.121 s (0.64×) | — | 0.074 s (0.39×) |
| json | 0.549 s | 0.327 s (0.60×) | 0.302 s (0.55×) | — | 0.281 s (0.51×) |
| kmeans | 0.858 s | 0.936 s (1.09×) | 0.995 s (1.16×) | — | 0.499 s (0.58×) |
| kmp | 0.123 s | 0.071 s (0.58×) | 0.159 s (1.30×) | — | 0.176 s (1.44×) |
| knapsack | 0.096 s | 0.100 s (1.04×) | 0.056 s (0.59×) | — | 0.070 s (0.73×) |
| knight | 0.490 s | 0.703 s (1.43×) | 0.965 s (1.97×) | — | 0.445 s (0.91×) |
| langton | 0.225 s | 0.211 s (0.94×) | 0.193 s (0.86×) | — | 0.194 s (0.86×) |
| lcs | 0.900 s | 0.891 s (0.99×) | 0.339 s (0.38×) | — | 0.339 s (0.38×) |
| levenshtein | 0.155 s | 0.065 s (0.42×) | 0.174 s (1.12×) | — | 0.144 s (0.93×) |
| life | 0.682 s | 0.798 s (1.17×) | 1.994 s (2.92×) | — | 0.795 s (1.17×) |
| lis | 0.297 s | 0.292 s (0.98×) | 0.115 s (0.39×) | — | 0.115 s (0.39×) |
| lisp | 0.201 s | 0.180 s (0.90×) | 0.383 s (1.90×) | — | 0.208 s (1.03×) |
| lru | 0.034 s | 0.035 s (1.02×) | 0.043 s (1.26×) | — | 0.044 s (1.31×) |
| lz77 | 0.008 s | 0.008 s (1.07×) | 0.015 s (1.89×) | — | 0.015 s (1.94×) |
| lzw | 0.062 s | 0.063 s (1.02×) | 0.078 s (1.27×) | — | 0.073 s (1.18×) |
| manacher | 0.049 s | 0.054 s (1.10×) | 0.061 s (1.24×) | — | 0.056 s (1.15×) |
| mandelbrot | 0.626 s | 0.663 s (1.06×) | 0.199 s (0.32×) | 0.196 s (0.31×) | 0.070 s (0.11×) |
| mapcount | 0.061 s | 0.093 s (1.54×) | 0.086 s (1.43×) | — | 0.088 s (1.45×) |
| markdown | 0.224 s | 0.302 s (1.35×) | 0.551 s (2.46×) | — | 0.285 s (1.27×) |
| matchain | 0.029 s | 0.032 s (1.09×) | 0.052 s (1.79×) | — | 0.045 s (1.55×) |
| matmul | 0.270 s | 0.274 s (1.01×) | 0.092 s (0.34×) | 0.469 s (1.73×) | 0.057 s (0.21×) |
| maze | 0.023 s | 0.036 s (1.53×) | 0.028 s (1.18×) | — | 0.027 s (1.15×) |
| md5 | 0.033 s | 0.038 s (1.17×) | 0.034 s (1.04×) | — | 0.033 s (1.00×) |
| millerrabin | 0.898 s | 0.976 s (1.09×) | 1.427 s (1.59×) | — | 0.416 s (0.46×) |
| montecarlo | 0.276 s | 0.286 s (1.04×) | 0.278 s (1.01×) | — | 0.132 s (0.48×) |
| mst | 0.225 s | 0.076 s (0.34×) | 0.096 s (0.43×) | — | 0.078 s (0.35×) |
| murmur3 | 0.012 s | 0.012 s (1.01×) | 0.040 s (3.33×) | — | 0.038 s (3.13×) |
| nbody | 0.090 s | 0.098 s (1.09×) | 0.067 s (0.75×) | — | 0.067 s (0.75×) |
| nqueens | 1.313 s | 1.317 s (1.00×) | 1.560 s (1.19×) | — | 0.534 s (0.41×) |
| numparse | 0.261 s | 0.365 s (1.40×) | 0.436 s (1.67×) | — | 0.362 s (1.39×) |
| pagerank | 0.128 s | 0.061 s (0.48×) | 0.136 s (1.06×) | — | 0.113 s (0.88×) |
| partitions | 0.078 s | 0.072 s (0.93×) | 0.081 s (1.04×) | — | 0.081 s (1.04×) |
| paths | 0.071 s | 0.075 s (1.06×) | 0.074 s (1.05×) | 0.047 s (0.67×) | 0.074 s (1.05×) |
| pip | 0.475 s | 0.897 s (1.89×) | 0.534 s (1.12×) | — | 0.269 s (0.57×) |
| polyeval | 0.140 s | 0.152 s (1.08×) | 0.142 s (1.01×) | — | 0.053 s (0.38×) |
| prefix_sum | 0.296 s | 0.691 s (2.33×) | 0.298 s (1.01×) | 0.174 s (0.59×) | 0.176 s (0.59×) |
| qoi | 0.031 s | 0.042 s (1.36×) | 0.103 s (3.35×) | 0.030 s (0.98×) | 0.061 s (2.00×) |
| radix | 0.336 s | 0.342 s (1.02×) | 0.525 s (1.56×) | — | 0.463 s (1.38×) |
| randwalk | 0.198 s | 0.198 s (1.00×) | 0.566 s (2.86×) | — | 0.172 s (0.87×) |
| rangemin | 0.337 s | 0.363 s (1.08×) | 0.471 s (1.40×) | — | 0.247 s (0.73×) |
| records | 0.032 s | 0.101 s (3.19×) | 0.104 s (3.30×) | 0.059 s (1.88×) | 0.069 s (2.19×) |
| regex | 0.066 s | 0.080 s (1.21×) | 0.089 s (1.35×) | — | 0.046 s (0.70×) |
| rle | 0.027 s | 0.027 s (1.03×) | 0.112 s (4.20×) | — | 0.107 s (4.00×) |
| roman | 0.082 s | 0.223 s (2.70×) | 0.242 s (2.94×) | — | 0.115 s (1.39×) |
| rotate | 0.350 s | 0.442 s (1.26×) | 0.431 s (1.23×) | — | 0.532 s (1.52×) |
| rule110 | 0.338 s | 0.464 s (1.37×) | 1.977 s (5.85×) | — | 1.052 s (3.11×) |
| sandpile | 0.260 s | 0.687 s (2.65×) | 0.766 s (2.95×) | — | 0.767 s (2.96×) |
| scale | 0.498 s | 0.568 s (1.14×) | 0.290 s (0.58×) | 0.361 s (0.73×) | 0.138 s (0.28×) |
| segments | 0.126 s | 0.137 s (1.09×) | 0.133 s (1.06×) | — | 0.070 s (0.55×) |
| select | 1.084 s | 1.273 s (1.17×) | 1.273 s (1.17×) | — | 0.750 s (0.69×) |
| semver | 0.393 s | 0.417 s (1.06×) | 0.593 s (1.51×) | — | 0.336 s (0.85×) |
| sha1 | 0.019 s | 0.021 s (1.12×) | 0.034 s (1.83×) | — | 0.033 s (1.77×) |
| sha256 | 0.015 s | 0.017 s (1.11×) | 0.027 s (1.74×) | — | 0.026 s (1.67×) |
| shuffle | 0.136 s | 0.136 s (1.00×) | 0.165 s (1.21×) | — | 0.159 s (1.18×) |
| sieve | 0.233 s | 0.287 s (1.23×) | 0.523 s (2.25×) | — | 0.234 s (1.01×) |
| siphash | 0.045 s | 0.046 s (1.01×) | 0.031 s (0.69×) | — | 0.019 s (0.41×) |
| sort | 1.872 s | 0.255 s (0.14×) | 0.505 s (0.27×) | 0.155 s (0.08×) | 0.257 s (0.14×) |
| soundex | 0.268 s | 0.308 s (1.15×) | 0.297 s (1.11×) | — | 0.160 s (0.60×) |
| sudoku | 0.284 s | 0.363 s (1.28×) | 0.814 s (2.87×) | — | 0.630 s (2.22×) |
| sum_of_squares | 0.038 s | 0.070 s (1.84×) | 0.022 s (0.58×) | 0.048 s (1.25×) | 0.014 s (0.37×) |
| template | 0.116 s | 0.244 s (2.10×) | 0.396 s (3.40×) | — | 0.234 s (2.01×) |
| tokenize | 0.075 s | 0.042 s (0.56×) | 0.064 s (0.85×) | — | 0.034 s (0.45×) |
| topo | 0.039 s | 0.058 s (1.49×) | 0.078 s (2.01×) | — | 0.060 s (1.54×) |
| totient | 0.216 s | 0.223 s (1.04×) | 0.255 s (1.18×) | — | 0.240 s (1.11×) |
| traffic | 0.266 s | 0.989 s (3.72×) | 0.420 s (1.58×) | — | 0.272 s (1.02×) |
| translit | 0.032 s | 0.035 s (1.12×) | 0.063 s (2.00×) | — | 0.060 s (1.91×) |
| tree | 1.158 s | 1.302 s (1.12×) | 0.380 s (0.33×) | 0.770 s (0.67×) | 0.195 s (0.17×) |
| trie | 0.042 s | 0.062 s (1.50×) | 0.099 s (2.38×) | — | 0.076 s (1.83×) |
| tsp | 0.263 s | 0.362 s (1.37×) | 0.617 s (2.34×) | — | 0.265 s (1.01×) |
| ui | — | — | 0.101 s | — | 0.076 s |
| url | 0.198 s | 0.119 s (0.60×) | 0.377 s (1.90×) | — | 0.186 s (0.94×) |
| utf8 | 0.071 s | 0.083 s (1.16×) | 0.098 s (1.38×) | — | 0.040 s (0.57×) |
| varint | 0.060 s | 0.070 s (1.18×) | 0.118 s (1.98×) | — | 0.110 s (1.84×) |
| vm | 0.018 s | 0.028 s (1.56×) | 0.026 s (1.48×) | — | 0.026 s (1.47×) |
| wordfreq | 0.138 s | 0.068 s (0.49×) | 0.232 s (1.68×) | — | 0.208 s (1.51×) |
| wordwrap | 0.071 s | 0.250 s (3.53×) | 0.282 s (3.97×) | — | 0.255 s (3.60×) |
| xmltags | 0.087 s | 0.067 s (0.77×) | 0.314 s (3.62×) | — | 0.205 s (2.37×) |
| xxhash32 | 0.012 s | 0.011 s (0.97×) | 0.039 s (3.32×) | — | 0.037 s (3.16×) |
| xxhash64 | 0.010 s | 0.011 s (1.03×) | 0.013 s (1.22×) | — | 0.013 s (1.26×) |
| zalgo | 0.031 s | 0.040 s (1.28×) | 0.048 s (1.52×) | — | 0.039 s (1.26×) |

| Benchmark | Limited by | C | Rust | Mimic, 1 core | Rust + Rayon, all cores | Mimic, all cores |
|---|---|---|---|---|---|---|
| mandelbrot | compute | 3% | 3% | 9% | 4% | 13% |
| matmul | compute | 8% | 8% | 24% | 2% | 19% |
| prefix_sum | memory | 18% | 8% | 18% | 13% | 12% |

How this was measured: 2026-12-19 18:01 UTC, a GitHub-hosted runner (shared), Intel64 Family 6 Model 207 Stepping 2, GenuineIntel, 4 cores, Windows 2025Server (10.0.26100); commit 15be01a3c42a, mimic 0.4.4 (15be01a3c, LLVM 23.1.4); C: clang version 23.1.4, -O3 -march=native; Rust: rustc 1.100.1 (20ddd0171 2026-11-25), -C opt-level=3 -C target-cpu=native; best of 5 runs after a warm-up; Python 3.12.10 for the runner.

### The whole corpus on CI machines (0.4.3, 2026-11-29)

All benchmarks of the corpus on GitHub's CI machines, run [46212685337](https://github.com/mimiccodes/mimic/actions/runs/46212685337): best of 5 runs after a warm-up; each ratio is to C (below 1.0 is faster than C). C and Rust run their sequential versions on one core; Rust + Rayon is the parallel Rust version, where there is one.

Against 0.4.2 (the same machines, [phase pages](https://github.com/mimiccodes/mimic/tree/bench/phases/0.4.2)), Mimic's ratio to C, geometric mean over every benchmark measured in both:

| System | 0.4.2, 1 core | 0.4.3, 1 core | 0.4.2, all cores | 0.4.3, all cores |
|---|---|---|---|---|
| Linux x86-64 | 2.51× | 2.24× | 1.55× | 1.39× |
| macOS arm64 | 2.29× | 1.99× | 1.43× | 1.22× |
| Windows x86-64 | 2.40× | 2.11× | 1.67× | 1.48× |

Faster on one core on all three systems by more than 10%: `lz77` 139.61×, `vm` 12.98×, `brainf` 5.77×, `sha256` 4.11×, `siphash` 3.87×, `trie` 3.70×, `qoi` 2.67×, `levenshtein` 1.90×, `mandelbrot` 1.72×, `anagram` 1.53×, `sha1` 1.48×, `semver` 1.42×, `markdown` 1.38×, `soundex` 1.33×, `dither` 1.32×, `template` 1.27×, `tokenize` 1.20×, `maze` 1.20× (times faster, geometric mean of the three).
Slower on all three by more than 10%: `coins` 1.17× slower.

**Linux x86-64** (AMD EPYC 9V74 80-Core Processor, Linux 7.0.0-1020-azure, 4 cores, load average 2.0 at the end)

| Benchmark | C | Rust | Mimic, 1 core | Rust + Rayon, all cores | Mimic, all cores |
|---|---|---|---|---|---|
| adler32 | 0.028 s | 0.028 s (1.00×) | 0.059 s (2.09×) | — | 0.046 s (1.62×) |
| aho | 0.024 s | 0.023 s (0.98×) | 0.207 s (8.77×) | — | 0.124 s (5.25×) |
| anagram | 0.063 s | 0.054 s (0.87×) | 0.165 s (2.64×) | — | 0.089 s (1.43×) |
| base32 | 0.011 s | 0.021 s (1.88×) | 0.038 s (3.50×) | — | 0.019 s (1.75×) |
| base64 | 0.016 s | 0.017 s (1.06×) | 0.105 s (6.55×) | — | 0.055 s (3.43×) |
| bellman | 0.015 s | 0.018 s (1.16×) | 0.067 s (4.38×) | — | 0.039 s (2.58×) |
| bfs | 0.019 s | 0.026 s (1.38×) | 0.169 s (8.98×) | — | 0.152 s (8.08×) |
| bigfact | 0.178 s | 0.169 s (0.95×) | 0.168 s (0.94×) | — | 0.169 s (0.95×) |
| bigmul | 0.146 s | 0.146 s (1.00×) | 0.653 s (4.46×) | — | 0.356 s (2.43×) |
| bipartite | 0.015 s | 0.032 s (2.22×) | 0.036 s (2.51×) | — | 0.026 s (1.76×) |
| bitpack | 0.047 s | 0.044 s (0.95×) | 0.087 s (1.86×) | — | 0.043 s (0.93×) |
| bitset | 0.022 s | 0.023 s (1.03×) | 0.024 s (1.08×) | — | 0.013 s (0.57×) |
| blackscholes | 1.050 s | 0.638 s (0.61×) | 1.089 s (1.04×) | — | 0.396 s (0.38×) |
| bloom | 0.035 s | 0.036 s (1.01×) | 0.083 s (2.36×) | — | 0.063 s (1.77×) |
| brainf | 0.021 s | 0.015 s (0.72×) | 0.060 s (2.82×) | — | 0.060 s (2.82×) |
| bsearch | 0.686 s | 0.550 s (0.80×) | 0.587 s (0.86×) | — | 0.184 s (0.27×) |
| bwt | 0.143 s | 0.048 s (0.33×) | 0.265 s (1.86×) | — | 0.098 s (0.69×) |
| catalan | 0.091 s | 0.244 s (2.68×) | 0.424 s (4.66×) | — | 0.469 s (5.16×) |
| chacha20 | 0.018 s | 0.022 s (1.21×) | 0.184 s (10.30×) | — | 0.120 s (6.74×) |
| coins | 0.137 s | 0.137 s (1.00×) | 0.373 s (2.72×) | — | 0.362 s (2.64×) |
| collatz | 0.390 s | 0.383 s (0.98×) | 0.336 s (0.86×) | — | 0.120 s (0.31×) |
| components | 0.016 s | 0.030 s (1.92×) | 0.018 s (1.16×) | — | 0.020 s (1.26×) |
| coprime | 0.366 s | 0.371 s (1.01×) | 0.449 s (1.22×) | — | 0.156 s (0.43×) |
| crc32 | 0.023 s | 0.023 s (1.01×) | 0.047 s (2.06×) | — | 0.033 s (1.48×) |
| crc64 | 0.023 s | 0.023 s (1.00×) | 0.023 s (1.03×) | — | 0.022 s (0.95×) |
| csv | 0.057 s | 0.048 s (0.84×) | 0.279 s (4.87×) | — | 0.142 s (2.47×) |
| dct | 0.142 s | 0.175 s (1.23×) | 0.379 s (2.67×) | — | 0.201 s (1.42×) |
| diff | 0.042 s | 0.052 s (1.25×) | 0.126 s (3.02×) | — | 0.058 s (1.39×) |
| dither | 0.153 s | 0.095 s (0.63×) | 0.345 s (2.26×) | — | 0.129 s (0.85×) |
| expr | 0.110 s | 0.074 s (0.67×) | 0.282 s (2.57×) | — | 0.123 s (1.13×) |
| fenwick | 0.082 s | 0.082 s (1.00×) | 0.087 s (1.07×) | — | 0.062 s (0.76×) |
| fft | 0.199 s | 0.200 s (1.00×) | 1.049 s (5.26×) | — | 0.520 s (2.61×) |
| fib | 0.091 s | 0.104 s (1.15×) | 0.087 s (0.96×) | 0.038 s (0.42×) | 0.037 s (0.40×) |
| fibmod | 0.295 s | 0.294 s (1.00×) | 0.232 s (0.79×) | — | 0.072 s (0.24×) |
| filters | 0.184 s | 0.132 s (0.72×) | 0.238 s (1.30×) | 0.132 s (0.72×) | 0.105 s (0.57×) |
| flood | 0.101 s | 0.103 s (1.02×) | 0.203 s (2.02×) | — | 0.197 s (1.95×) |
| floyd | 0.219 s | 0.076 s (0.35×) | 0.938 s (4.29×) | — | 0.498 s (2.28×) |
| fnv1a | 0.014 s | 0.014 s (1.01×) | 0.038 s (2.78×) | — | 0.025 s (1.84×) |
| gauss | 0.126 s | 0.128 s (1.01×) | 0.796 s (6.30×) | — | 0.443 s (3.50×) |
| hashmap | 0.077 s | 0.079 s (1.02×) | 0.119 s (1.55×) | — | 0.090 s (1.17×) |
| heap | 0.113 s | 0.120 s (1.07×) | 0.142 s (1.26×) | — | 0.143 s (1.26×) |
| heat | 0.181 s | 0.439 s (2.42×) | 1.171 s (6.47×) | — | 0.598 s (3.30×) |
| histeq | 0.067 s | 0.060 s (0.89×) | 0.243 s (3.61×) | — | 0.122 s (1.81×) |
| http | 0.264 s | 0.513 s (1.95×) | 0.346 s (1.31×) | — | 0.297 s (1.12×) |
| http_echo | 0.391 s | 0.728 s (1.86×) | 0.482 s (1.23×) | — | 0.444 s (1.14×) |
| http_parse | 0.056 s | 0.054 s (0.97×) | 0.338 s (6.09×) | — | 0.302 s (5.44×) |
| http_route | 0.379 s | 0.591 s (1.56×) | 0.501 s (1.32×) | — | 0.429 s (1.13×) |
| huffman | 0.004 s | 0.004 s (1.08×) | 0.056 s (15.16×) | — | 0.054 s (14.54×) |
| hull | 0.395 s | 0.110 s (0.28×) | 0.132 s (0.33×) | — | 0.108 s (0.27×) |
| ini | 0.052 s | 0.077 s (1.48×) | 0.352 s (6.79×) | — | 0.218 s (4.21×) |
| integral | 0.153 s | 0.156 s (1.02×) | 0.476 s (3.11×) | — | 0.185 s (1.21×) |
| intervals | 0.263 s | 0.092 s (0.35×) | 0.072 s (0.27×) | — | 0.045 s (0.17×) |
| ising | 0.161 s | 0.147 s (0.92×) | 0.246 s (1.53×) | — | 0.094 s (0.58×) |
| json | 0.239 s | 0.217 s (0.91×) | 0.230 s (0.96×) | — | 0.220 s (0.92×) |
| kmeans | 0.650 s | 0.652 s (1.00×) | 0.714 s (1.10×) | — | 0.340 s (0.52×) |
| kmp | 0.083 s | 0.054 s (0.65×) | 0.223 s (2.70×) | — | 0.135 s (1.63×) |
| knapsack | 0.105 s | 0.105 s (1.00×) | 0.195 s (1.86×) | — | 0.150 s (1.43×) |
| knight | 0.365 s | 0.555 s (1.52×) | 0.731 s (2.00×) | — | 0.349 s (0.95×) |
| langton | 0.173 s | 0.165 s (0.95×) | 0.160 s (0.92×) | — | 0.160 s (0.92×) |
| lcs | 0.243 s | 0.234 s (0.96×) | 0.418 s (1.72×) | — | 0.418 s (1.72×) |
| levenshtein | 0.110 s | 0.055 s (0.50×) | 0.230 s (2.10×) | — | 0.191 s (1.74×) |
| life | 0.549 s | 0.788 s (1.43×) | 2.001 s (3.65×) | — | 0.758 s (1.38×) |
| lis | 0.204 s | 0.187 s (0.92×) | 0.192 s (0.94×) | — | 0.192 s (0.94×) |
| lisp | 0.138 s | 0.109 s (0.79×) | 0.354 s (2.57×) | — | 0.153 s (1.12×) |
| lru | 0.026 s | 0.028 s (1.08×) | 0.065 s (2.51×) | — | 0.066 s (2.52×) |
| lz77 | 0.002 s | 0.003 s (1.12×) | 0.018 s (7.69×) | — | 0.013 s (5.65×) |
| lzw | 0.042 s | 0.042 s (1.02×) | 0.068 s (1.64×) | — | 0.058 s (1.39×) |
| manacher | 0.039 s | 0.040 s (1.01×) | 0.042 s (1.06×) | — | 0.035 s (0.89×) |
| mandelbrot | 0.490 s | 0.570 s (1.16×) | 0.155 s (0.32×) | 0.154 s (0.31×) | 0.056 s (0.12×) |
| markdown | 0.093 s | 0.152 s (1.64×) | 0.687 s (7.41×) | — | 0.305 s (3.29×) |
| matchain | 0.023 s | 0.025 s (1.09×) | 0.063 s (2.74×) | — | 0.044 s (1.94×) |
| matmul | 0.159 s | 0.159 s (1.00×) | 0.063 s (0.40×) | 0.359 s (2.25×) | 0.037 s (0.23×) |
| maze | 0.013 s | 0.018 s (1.34×) | 0.020 s (1.52×) | — | 0.019 s (1.48×) |
| md5 | 0.023 s | 0.022 s (0.97×) | 0.030 s (1.30×) | — | 0.027 s (1.16×) |
| millerrabin | 0.507 s | 0.585 s (1.15×) | 0.862 s (1.70×) | — | 0.250 s (0.49×) |
| montecarlo | 0.124 s | 0.125 s (1.01×) | 0.124 s (1.00×) | — | 0.059 s (0.47×) |
| mst | 0.159 s | 0.054 s (0.34×) | 0.058 s (0.36×) | — | 0.056 s (0.35×) |
| murmur3 | 0.007 s | 0.007 s (1.02×) | 0.033 s (4.90×) | — | 0.020 s (2.90×) |
| nbody | 0.088 s | 0.094 s (1.06×) | 0.052 s (0.59×) | — | 0.052 s (0.59×) |
| nqueens | 0.955 s | 0.958 s (1.00×) | 1.126 s (1.18×) | — | 0.360 s (0.38×) |
| numparse | 0.169 s | 0.258 s (1.53×) | 0.432 s (2.55×) | — | 0.267 s (1.57×) |
| pagerank | 0.098 s | 0.045 s (0.46×) | 0.114 s (1.16×) | — | 0.084 s (0.85×) |
| partitions | 0.094 s | 0.087 s (0.92×) | 0.089 s (0.95×) | — | 0.089 s (0.95×) |
| paths | 0.047 s | 0.053 s (1.13×) | 0.087 s (1.87×) | 0.032 s (0.70×) | 0.086 s (1.85×) |
| pip | 0.321 s | 0.532 s (1.66×) | 0.457 s (1.43×) | — | 0.224 s (0.70×) |
| polyeval | 0.124 s | 0.122 s (0.99×) | 0.141 s (1.14×) | — | 0.055 s (0.44×) |
| prefix_sum | 0.358 s | 0.383 s (1.07×) | 0.353 s (0.98×) | 0.217 s (0.61×) | 0.199 s (0.55×) |
| qoi | 0.021 s | 0.028 s (1.35×) | 0.107 s (5.15×) | 0.022 s (1.06×) | 0.080 s (3.84×) |
| radix | 0.107 s | 0.108 s (1.01×) | 0.316 s (2.95×) | — | 0.222 s (2.07×) |
| randwalk | 0.107 s | 0.107 s (1.00×) | 0.150 s (1.40×) | — | 0.070 s (0.66×) |
| rangemin | 0.274 s | 0.301 s (1.10×) | 1.117 s (4.08×) | — | 0.929 s (3.39×) |
| records | 0.020 s | 0.088 s (4.36×) | 0.080 s (3.98×) | 0.054 s (2.69×) | 0.044 s (2.20×) |
| regex | 0.042 s | 0.045 s (1.07×) | 0.101 s (2.40×) | — | 0.052 s (1.24×) |
| rle | 0.019 s | 0.018 s (0.94×) | 0.311 s (16.12×) | — | 0.199 s (10.34×) |
| roman | 0.057 s | 0.142 s (2.48×) | 0.340 s (5.93×) | — | 0.151 s (2.64×) |
| rotate | 0.188 s | 0.267 s (1.42×) | 0.623 s (3.31×) | — | 0.351 s (1.86×) |
| rule110 | 0.278 s | 0.481 s (1.73×) | 1.778 s (6.41×) | — | 0.937 s (3.38×) |
| sandpile | 0.169 s | 0.662 s (3.93×) | 0.635 s (3.77×) | — | 0.635 s (3.77×) |
| scale | 0.178 s | 0.409 s (2.30×) | 0.497 s (2.79×) | 0.286 s (1.60×) | 0.254 s (1.43×) |
| segments | 0.088 s | 0.093 s (1.05×) | 0.117 s (1.33×) | — | 0.059 s (0.68×) |
| select | 0.748 s | 1.059 s (1.42×) | 1.774 s (2.37×) | — | 0.982 s (1.31×) |
| semver | 0.260 s | 0.268 s (1.03×) | 0.533 s (2.05×) | — | 0.267 s (1.03×) |
| sha1 | 0.011 s | 0.011 s (1.06×) | 0.028 s (2.60×) | — | 0.026 s (2.45×) |
| sha256 | 0.009 s | 0.009 s (1.07×) | 0.023 s (2.75×) | — | 0.020 s (2.40×) |
| shuffle | 0.134 s | 0.135 s (1.00×) | 0.267 s (2.00×) | — | 0.234 s (1.74×) |
| sieve | 0.142 s | 0.160 s (1.12×) | 0.749 s (5.26×) | — | 0.374 s (2.62×) |
| siphash | 0.032 s | 0.032 s (1.00×) | 0.016 s (0.49×) | — | 0.008 s (0.26×) |
| sort | 0.704 s | 0.194 s (0.28×) | 0.180 s (0.26×) | 0.117 s (0.17×) | 0.110 s (0.16×) |
| soundex | 0.209 s | 0.140 s (0.67×) | 0.792 s (3.80×) | — | 0.332 s (1.59×) |
| sudoku | 0.203 s | 0.250 s (1.23×) | 0.564 s (2.78×) | — | 0.369 s (1.81×) |
| sum_of_squares | 0.014 s | 0.037 s (2.66×) | 0.014 s (1.01×) | 0.021 s (1.52×) | 0.008 s (0.56×) |
| template | 0.080 s | 0.123 s (1.53×) | 0.333 s (4.14×) | — | 0.186 s (2.31×) |
| tokenize | 0.029 s | 0.026 s (0.90×) | 0.209 s (7.21×) | — | 0.109 s (3.76×) |
| topo | 0.023 s | 0.031 s (1.31×) | 0.112 s (4.82×) | — | 0.088 s (3.78×) |
| totient | 0.169 s | 0.180 s (1.07×) | 0.241 s (1.43×) | — | 0.224 s (1.33×) |
| traffic | 0.129 s | 0.739 s (5.75×) | 1.286 s (10.00×) | — | 0.530 s (4.12×) |
| translit | 0.021 s | 0.026 s (1.24×) | 0.288 s (13.48×) | — | 0.201 s (9.39×) |
| tree | 0.448 s | 0.631 s (1.41×) | 0.287 s (0.64×) | 0.393 s (0.88×) | 0.198 s (0.44×) |
| trie | 0.037 s | 0.026 s (0.70×) | 0.082 s (2.20×) | — | 0.050 s (1.34×) |
| tsp | 0.179 s | 0.253 s (1.42×) | 1.211 s (6.78×) | — | 0.528 s (2.96×) |
| ui | — | — | 0.074 s | — | 0.051 s |
| url | 0.072 s | 0.077 s (1.08×) | 0.689 s (9.60×) | — | 0.283 s (3.95×) |
| utf8 | 0.049 s | 0.059 s (1.19×) | 0.160 s (3.24×) | — | 0.061 s (1.23×) |
| varint | 0.059 s | 0.068 s (1.17×) | 0.141 s (2.40×) | — | 0.116 s (1.98×) |
| vm | 0.014 s | 0.018 s (1.28×) | 0.043 s (3.01×) | — | 0.043 s (3.01×) |
| wordfreq | 0.133 s | 0.048 s (0.36×) | 0.393 s (2.94×) | — | 0.217 s (1.62×) |
| wordwrap | 0.034 s | 0.176 s (5.14×) | 0.271 s (7.91×) | — | 0.183 s (5.33×) |
| xmltags | 0.050 s | 0.044 s (0.89×) | 0.289 s (5.84×) | — | 0.176 s (3.56×) |
| xxhash32 | 0.005 s | 0.005 s (1.02×) | 0.033 s (6.42×) | — | 0.019 s (3.72×) |
| xxhash64 | 0.005 s | 0.005 s (1.14×) | 0.008 s (1.62×) | — | 0.006 s (1.24×) |
| zalgo | 0.025 s | 0.030 s (1.18×) | 0.036 s (1.44×) | — | 0.028 s (1.09×) |
| Benchmark | Limited by | C | Rust | Mimic, 1 core | Rust + Rayon, all cores | Mimic, all cores |
|---|---|---|---|---|---|---|
| mandelbrot | compute | 6% | 5% | 19% | 10% | 26% |
| matmul | compute | 23% | 23% | 58% | 5% | 50% |
| prefix_sum | memory | 7% | 6% | 7% | 8% | 9% |

**macOS arm64** (Apple M1 (Virtual), Darwin 24.6.0, 3 cores, load average 2.1 at the end)

| Benchmark | C | Rust | Mimic, 1 core | Rust + Rayon, all cores | Mimic, all cores |
|---|---|---|---|---|---|
| adler32 | 0.029 s | 0.035 s (1.23×) | 0.056 s (1.95×) | — | 0.050 s (1.73×) |
| aho | 0.025 s | 0.022 s (0.90×) | 0.144 s (5.81×) | — | 0.073 s (2.94×) |
| anagram | 0.035 s | 0.038 s (1.08×) | 0.194 s (5.52×) | — | 0.096 s (2.74×) |
| base32 | 0.014 s | 0.020 s (1.42×) | 0.033 s (2.36×) | — | 0.016 s (1.14×) |
| base64 | 0.014 s | 0.014 s (0.95×) | 0.047 s (3.25×) | — | 0.026 s (1.82×) |
| bellman | 0.015 s | 0.020 s (1.35×) | 0.050 s (3.34×) | — | 0.032 s (2.16×) |
| bfs | 0.015 s | 0.022 s (1.45×) | 0.089 s (5.81×) | — | 0.085 s (5.53×) |
| bigfact | 0.278 s | 0.279 s (1.00×) | 0.790 s (2.84×) | — | 0.795 s (2.86×) |
| bigmul | 0.313 s | 0.300 s (0.96×) | 0.616 s (1.97×) | — | 0.275 s (0.88×) |
| bipartite | 0.020 s | 0.039 s (1.92×) | 0.036 s (1.75×) | — | 0.021 s (1.03×) |
| bitpack | 0.027 s | 0.027 s (1.01×) | 0.044 s (1.64×) | — | 0.020 s (0.74×) |
| bitset | 0.042 s | 0.042 s (0.99×) | 0.042 s (1.00×) | — | 0.017 s (0.39×) |
| blackscholes | 0.614 s | 0.618 s (1.01×) | 0.770 s (1.25×) | — | 0.271 s (0.44×) |
| bloom | 0.043 s | 0.032 s (0.75×) | 0.064 s (1.49×) | — | 0.056 s (1.31×) |
| brainf | 0.020 s | 0.024 s (1.19×) | 0.073 s (3.64×) | — | 0.073 s (3.64×) |
| bsearch | 0.360 s | 0.248 s (0.69×) | 0.287 s (0.80×) | — | 0.107 s (0.30×) |
| bwt | 0.144 s | 0.045 s (0.31×) | 0.217 s (1.51×) | — | 0.083 s (0.58×) |
| catalan | 0.171 s | 0.197 s (1.15×) | 0.292 s (1.70×) | — | 0.320 s (1.87×) |
| chacha20 | 0.017 s | 0.023 s (1.35×) | 0.157 s (9.03×) | — | 0.066 s (3.81×) |
| coins | 0.123 s | 0.133 s (1.08×) | 0.422 s (3.43×) | — | 0.423 s (3.43×) |
| collatz | 0.458 s | 0.450 s (0.98×) | 0.956 s (2.09×) | — | 0.352 s (0.77×) |
| components | 0.017 s | 0.017 s (0.98×) | 0.022 s (1.27×) | — | 0.025 s (1.46×) |
| coprime | 0.355 s | 0.331 s (0.93×) | 0.402 s (1.13×) | — | 0.192 s (0.54×) |
| crc32 | 0.028 s | 0.029 s (1.04×) | 0.035 s (1.26×) | — | 0.029 s (1.06×) |
| crc64 | 0.026 s | 0.028 s (1.08×) | 0.028 s (1.08×) | — | 0.027 s (1.04×) |
| csv | 0.078 s | 0.052 s (0.67×) | 0.253 s (3.26×) | — | 0.113 s (1.45×) |
| dct | 0.148 s | 0.174 s (1.18×) | 0.298 s (2.01×) | — | 0.109 s (0.74×) |
| diff | 0.043 s | 0.061 s (1.42×) | 0.129 s (3.02×) | — | 0.046 s (1.07×) |
| dither | 0.146 s | 0.151 s (1.03×) | 0.314 s (2.15×) | — | 0.131 s (0.90×) |
| expr | 0.093 s | 0.095 s (1.02×) | 0.321 s (3.46×) | — | 0.150 s (1.62×) |
| fenwick | 0.078 s | 0.073 s (0.94×) | 0.087 s (1.12×) | — | 0.068 s (0.87×) |
| fft | 0.138 s | 0.138 s (1.00×) | 0.741 s (5.37×) | — | 0.351 s (2.54×) |
| fib | 0.127 s | 0.131 s (1.03×) | 0.128 s (1.01×) | 0.046 s (0.36×) | 0.046 s (0.36×) |
| fibmod | 0.293 s | 0.292 s (1.00×) | 0.281 s (0.96×) | — | 0.098 s (0.33×) |
| filters | 0.174 s | 0.180 s (1.03×) | 0.244 s (1.40×) | 0.084 s (0.49×) | 0.100 s (0.58×) |
| flood | 0.100 s | 0.092 s (0.92×) | 0.192 s (1.92×) | — | 0.182 s (1.82×) |
| floyd | 0.323 s | 0.158 s (0.49×) | 0.906 s (2.80×) | — | 0.538 s (1.66×) |
| fnv1a | 0.023 s | 0.024 s (1.04×) | 0.065 s (2.88×) | — | 0.035 s (1.53×) |
| gauss | 0.219 s | 0.220 s (1.00×) | 0.721 s (3.29×) | — | 0.363 s (1.66×) |
| hashmap | 0.073 s | 0.104 s (1.44×) | 0.119 s (1.64×) | — | 0.086 s (1.18×) |
| heap | 0.159 s | 0.151 s (0.95×) | 0.203 s (1.28×) | — | 0.260 s (1.64×) |
| heat | 0.530 s | 0.579 s (1.09×) | 1.709 s (3.23×) | — | 0.700 s (1.32×) |
| histeq | 0.117 s | 0.113 s (0.97×) | 0.373 s (3.19×) | — | 0.123 s (1.05×) |
| http | 0.364 s | 0.617 s (1.70×) | 0.512 s (1.41×) | — | 0.469 s (1.29×) |
| http_echo | 0.500 s | 0.533 s (1.07×) | 1.008 s (2.02×) | — | 0.599 s (1.20×) |
| http_parse | 0.096 s | 0.063 s (0.66×) | 0.341 s (3.55×) | — | 0.303 s (3.16×) |
| http_route | 0.379 s | 0.852 s (2.25×) | 0.768 s (2.03×) | — | 0.649 s (1.71×) |
| huffman | 0.007 s | 0.008 s (1.15×) | 0.072 s (10.33×) | — | 0.074 s (10.59×) |
| hull | 0.263 s | 0.118 s (0.45×) | 0.181 s (0.69×) | — | 0.117 s (0.45×) |
| ini | 0.109 s | 0.096 s (0.88×) | 0.316 s (2.90×) | — | 0.249 s (2.29×) |
| integral | 0.301 s | 0.251 s (0.83×) | 0.321 s (1.07×) | — | 0.202 s (0.67×) |
| intervals | 0.242 s | 0.093 s (0.38×) | 0.064 s (0.27×) | — | 0.047 s (0.19×) |
| ising | 0.181 s | 0.180 s (1.00×) | 0.149 s (0.83×) | — | 0.099 s (0.55×) |
| json | 0.301 s | 0.225 s (0.75×) | 0.221 s (0.73×) | — | 0.199 s (0.66×) |
| kmeans | 0.772 s | 0.525 s (0.68×) | 0.849 s (1.10×) | — | 0.577 s (0.75×) |
| kmp | 0.119 s | 0.099 s (0.83×) | 0.283 s (2.39×) | — | 0.139 s (1.17×) |
| knapsack | 0.101 s | 0.102 s (1.01×) | 0.264 s (2.62×) | — | 0.225 s (2.23×) |
| knight | 0.425 s | 0.613 s (1.44×) | 1.074 s (2.52×) | — | 0.420 s (0.99×) |
| langton | 0.138 s | 0.145 s (1.05×) | 0.305 s (2.22×) | — | 0.309 s (2.24×) |
| lcs | 0.909 s | 0.913 s (1.00×) | 1.041 s (1.14×) | — | 0.958 s (1.05×) |
| levenshtein | 0.065 s | 0.090 s (1.38×) | 0.292 s (4.49×) | — | 0.248 s (3.82×) |
| life | 0.596 s | 0.857 s (1.44×) | 1.760 s (2.95×) | — | 0.815 s (1.37×) |
| lis | 0.204 s | 0.107 s (0.52×) | 0.119 s (0.59×) | — | 0.127 s (0.62×) |
| lisp | 0.168 s | 0.146 s (0.87×) | 0.476 s (2.83×) | — | 0.181 s (1.07×) |
| lru | 0.034 s | 0.036 s (1.06×) | 0.111 s (3.28×) | — | 0.120 s (3.52×) |
| lz77 | 0.007 s | 0.007 s (1.10×) | 0.028 s (4.28×) | — | 0.031 s (4.65×) |
| lzw | 0.073 s | 0.059 s (0.80×) | 0.115 s (1.57×) | — | 0.124 s (1.69×) |
| manacher | 0.069 s | 0.051 s (0.73×) | 0.054 s (0.78×) | — | 0.058 s (0.84×) |
| mandelbrot | 0.792 s | 0.796 s (1.01×) | 0.539 s (0.68×) | 0.309 s (0.39×) | 0.225 s (0.28×) |
| markdown | 0.136 s | 0.219 s (1.60×) | 0.837 s (6.14×) | — | 0.439 s (3.21×) |
| matchain | 0.024 s | 0.024 s (1.00×) | 0.052 s (2.17×) | — | 0.060 s (2.52×) |
| matmul | 0.224 s | 0.238 s (1.06×) | 0.035 s (0.16×) | 0.278 s (1.24×) | 0.031 s (0.14×) |
| maze | 0.012 s | 0.023 s (1.92×) | 0.021 s (1.69×) | — | 0.023 s (1.85×) |
| md5 | 0.038 s | 0.033 s (0.87×) | 0.041 s (1.08×) | — | 0.036 s (0.96×) |
| millerrabin | 0.533 s | 0.642 s (1.20×) | 1.526 s (2.86×) | — | 0.620 s (1.16×) |
| montecarlo | 0.396 s | 0.326 s (0.82×) | 0.377 s (0.95×) | — | 0.164 s (0.41×) |
| mst | 0.164 s | 0.068 s (0.42×) | 0.080 s (0.49×) | — | 0.085 s (0.52×) |
| murmur3 | 0.013 s | 0.012 s (0.90×) | 0.025 s (1.83×) | — | 0.021 s (1.58×) |
| nbody | 0.052 s | 0.063 s (1.20×) | 0.048 s (0.91×) | — | 0.050 s (0.97×) |
| nqueens | 1.125 s | 1.152 s (1.02×) | 1.063 s (0.95×) | — | 0.382 s (0.34×) |
| numparse | 0.195 s | 0.217 s (1.11×) | 0.369 s (1.89×) | — | 0.256 s (1.31×) |
| pagerank | 0.078 s | 0.046 s (0.59×) | 0.074 s (0.94×) | — | 0.049 s (0.63×) |
| partitions | 0.063 s | 0.060 s (0.95×) | 0.072 s (1.13×) | — | 0.072 s (1.13×) |
| paths | 0.048 s | 0.047 s (0.98×) | 0.093 s (1.93×) | 0.031 s (0.66×) | 0.083 s (1.74×) |
| pip | 0.443 s | 0.599 s (1.35×) | 0.696 s (1.57×) | — | 0.232 s (0.52×) |
| polyeval | 0.110 s | 0.123 s (1.11×) | 0.223 s (2.02×) | — | 0.084 s (0.76×) |
| prefix_sum | 0.138 s | 0.250 s (1.81×) | 0.136 s (0.99×) | 0.094 s (0.68×) | 0.088 s (0.63×) |
| qoi | 0.023 s | 0.025 s (1.10×) | 0.101 s (4.37×) | 0.020 s (0.85×) | 0.068 s (2.97×) |
| radix | 0.082 s | 0.111 s (1.34×) | 0.414 s (5.02×) | — | 0.373 s (4.53×) |
| randwalk | 0.261 s | 0.266 s (1.02×) | 0.568 s (2.18×) | — | 0.197 s (0.76×) |
| rangemin | 0.216 s | 0.191 s (0.88×) | 0.473 s (2.18×) | — | 0.370 s (1.71×) |
| records | 0.016 s | 0.040 s (2.61×) | 0.067 s (4.30×) | 0.065 s (4.17×) | 0.025 s (1.62×) |
| regex | 0.066 s | 0.075 s (1.14×) | 0.136 s (2.07×) | — | 0.085 s (1.29×) |
| rle | 0.033 s | 0.035 s (1.07×) | 0.232 s (7.10×) | — | 0.116 s (3.56×) |
| roman | 0.068 s | 0.117 s (1.71×) | 0.378 s (5.53×) | — | 0.137 s (2.01×) |
| rotate | 0.230 s | 0.375 s (1.63×) | 0.484 s (2.11×) | — | 0.249 s (1.08×) |
| rule110 | 0.433 s | 0.486 s (1.12×) | 0.897 s (2.07×) | — | 0.357 s (0.82×) |
| sandpile | 0.509 s | 0.651 s (1.28×) | 0.600 s (1.18×) | — | 0.590 s (1.16×) |
| scale | 0.168 s | 0.282 s (1.68×) | 0.376 s (2.24×) | 0.155 s (0.92×) | 0.143 s (0.85×) |
| segments | 0.105 s | 0.163 s (1.56×) | 0.103 s (0.98×) | — | 0.038 s (0.37×) |
| select | 0.700 s | 0.776 s (1.11×) | 1.264 s (1.81×) | — | 0.699 s (1.00×) |
| semver | 0.255 s | 0.236 s (0.92×) | 0.559 s (2.19×) | — | 0.247 s (0.97×) |
| sha1 | 0.023 s | 0.023 s (1.02×) | 0.035 s (1.51×) | — | 0.031 s (1.37×) |
| sha256 | 0.015 s | 0.016 s (1.04×) | 0.020 s (1.33×) | — | 0.020 s (1.29×) |
| shuffle | 0.100 s | 0.089 s (0.89×) | 0.276 s (2.76×) | — | 0.260 s (2.60×) |
| sieve | 0.193 s | 0.234 s (1.21×) | 0.738 s (3.83×) | — | 0.273 s (1.42×) |
| siphash | 0.035 s | 0.037 s (1.05×) | 0.050 s (1.44×) | — | 0.022 s (0.62×) |
| sort | 1.019 s | 0.159 s (0.16×) | 0.097 s (0.10×) | 0.137 s (0.13×) | 0.062 s (0.06×) |
| soundex | 0.190 s | 0.149 s (0.78×) | 0.830 s (4.36×) | — | 0.299 s (1.57×) |
| sudoku | 0.260 s | 0.248 s (0.95×) | 0.861 s (3.31×) | — | 0.533 s (2.05×) |
| sum_of_squares | 0.031 s | 0.046 s (1.49×) | 0.031 s (1.00×) | 0.031 s (1.00×) | 0.013 s (0.42×) |
| template | 0.103 s | 0.162 s (1.57×) | 0.359 s (3.48×) | — | 0.169 s (1.64×) |
| tokenize | 0.040 s | 0.032 s (0.81×) | 0.249 s (6.26×) | — | 0.087 s (2.19×) |
| topo | 0.024 s | 0.053 s (2.23×) | 0.085 s (3.57×) | — | 0.058 s (2.43×) |
| totient | 0.162 s | 0.162 s (1.01×) | 0.395 s (2.44×) | — | 0.400 s (2.47×) |
| traffic | 0.256 s | 0.301 s (1.18×) | 0.512 s (2.00×) | — | 0.280 s (1.10×) |
| translit | 0.032 s | 0.038 s (1.19×) | 0.286 s (8.94×) | — | 0.134 s (4.20×) |
| tree | 0.315 s | 0.346 s (1.10×) | 0.198 s (0.63×) | 0.203 s (0.65×) | 0.108 s (0.34×) |
| trie | 0.037 s | 0.026 s (0.70×) | 0.054 s (1.45×) | — | 0.041 s (1.10×) |
| tsp | 0.148 s | 0.269 s (1.82×) | 0.598 s (4.05×) | — | 0.247 s (1.67×) |
| ui | — | — | 0.101 s | — | 0.054 s |
| url | 0.100 s | 0.087 s (0.88×) | 0.854 s (8.56×) | — | 0.293 s (2.94×) |
| utf8 | 0.052 s | 0.061 s (1.18×) | 0.156 s (3.00×) | — | 0.057 s (1.11×) |
| varint | 0.038 s | 0.045 s (1.16×) | 0.114 s (2.98×) | — | 0.098 s (2.56×) |
| vm | 0.014 s | 0.015 s (1.11×) | 0.059 s (4.28×) | — | 0.059 s (4.29×) |
| wordfreq | 0.080 s | 0.049 s (0.62×) | 0.433 s (5.40×) | — | 0.202 s (2.53×) |
| wordwrap | 0.057 s | 0.123 s (2.17×) | 0.196 s (3.45×) | — | 0.139 s (2.45×) |
| xmltags | 0.069 s | 0.048 s (0.68×) | 0.304 s (4.38×) | — | 0.160 s (2.30×) |
| xxhash32 | 0.007 s | 0.008 s (1.06×) | 0.013 s (1.79×) | — | 0.012 s (1.68×) |
| xxhash64 | 0.007 s | 0.007 s (0.96×) | 0.009 s (1.25×) | — | 0.007 s (1.02×) |
| zalgo | 0.021 s | 0.025 s (1.18×) | 0.033 s (1.55×) | — | 0.026 s (1.25×) |
| Benchmark | Limited by | C | Rust | Mimic, 1 core | Rust + Rayon, all cores | Mimic, all cores |
|---|---|---|---|---|---|---|
| mandelbrot | compute | 5% | 5% | 7% | 4% | 5% |
| matmul | compute | 20% | 19% | 130% | 5% | 49% |
| prefix_sum | memory | 12% | 6% | 12% | 15% | 16% |

**Windows x86-64** (AMD64 Family 26 Model 2 Stepping 1, AuthenticAMD, Windows 2025Server, 4 cores, load average 0.0 at the end)

| Benchmark | C | Rust | Mimic, 1 core | Rust + Rayon, all cores | Mimic, all cores |
|---|---|---|---|---|---|
| adler32 | 0.022 s | 0.024 s (1.07×) | 0.045 s (2.05×) | — | 0.050 s (2.26×) |
| aho | 0.021 s | 0.018 s (0.84×) | 0.173 s (8.11×) | — | 0.108 s (5.07×) |
| anagram | 0.043 s | 0.047 s (1.10×) | 0.149 s (3.47×) | — | 0.086 s (2.00×) |
| base32 | 0.009 s | 0.017 s (1.98×) | 0.028 s (3.20×) | — | 0.020 s (2.38×) |
| base64 | 0.011 s | 0.013 s (1.13×) | 0.052 s (4.49×) | — | 0.052 s (4.56×) |
| bellman | 0.017 s | 0.016 s (0.94×) | 0.059 s (3.52×) | — | 0.040 s (2.38×) |
| bfs | 0.016 s | 0.022 s (1.39×) | 0.127 s (8.15×) | — | 0.120 s (7.74×) |
| bigfact | 0.134 s | 0.135 s (1.01×) | 0.138 s (1.03×) | — | 0.138 s (1.03×) |
| bigmul | 0.076 s | 0.077 s (1.01×) | 0.428 s (5.63×) | — | 0.231 s (3.04×) |
| bipartite | 0.020 s | 0.064 s (3.16×) | 0.039 s (1.94×) | — | 0.031 s (1.54×) |
| bitpack | 0.024 s | 0.022 s (0.93×) | 0.044 s (1.81×) | — | 0.045 s (1.87×) |
| bitset | 0.016 s | 0.017 s (1.04×) | 0.021 s (1.31×) | — | 0.017 s (1.08×) |
| blackscholes | 0.770 s | 0.398 s (0.52×) | 0.818 s (1.06×) | — | 0.326 s (0.42×) |
| bloom | 0.030 s | 0.030 s (1.01×) | 0.052 s (1.71×) | — | 0.045 s (1.48×) |
| brainf | 0.015 s | 0.014 s (0.93×) | 0.052 s (3.58×) | — | 0.052 s (3.55×) |
| bsearch | 0.611 s | 0.527 s (0.86×) | 0.508 s (0.83×) | — | 0.161 s (0.26×) |
| bwt | 0.165 s | 0.051 s (0.31×) | 0.222 s (1.34×) | — | 0.091 s (0.55×) |
| catalan | 0.046 s | 0.167 s (3.60×) | 0.278 s (5.99×) | — | 0.361 s (7.79×) |
| chacha20 | 0.020 s | 0.022 s (1.11×) | 0.130 s (6.61×) | — | 0.085 s (4.33×) |
| coins | 0.097 s | 0.096 s (0.99×) | 0.306 s (3.15×) | — | 0.338 s (3.48×) |
| collatz | 0.316 s | 0.321 s (1.02×) | 0.378 s (1.20×) | — | 0.103 s (0.33×) |
| components | 0.017 s | 0.026 s (1.50×) | 0.021 s (1.22×) | — | 0.025 s (1.42×) |
| coprime | 0.373 s | 0.360 s (0.96×) | 0.399 s (1.07×) | — | 0.153 s (0.41×) |
| crc32 | 0.023 s | 0.022 s (0.97×) | 0.035 s (1.56×) | — | 0.039 s (1.74×) |
| crc64 | 0.021 s | 0.021 s (0.99×) | 0.024 s (1.17×) | — | 0.024 s (1.17×) |
| csv | 0.065 s | 0.043 s (0.66×) | 0.238 s (3.68×) | — | 0.136 s (2.10×) |
| dct | 0.089 s | 0.093 s (1.05×) | 0.249 s (2.81×) | — | 0.142 s (1.60×) |
| diff | 0.037 s | 0.069 s (1.86×) | 0.124 s (3.36×) | — | 0.054 s (1.45×) |
| dither | 0.104 s | 0.086 s (0.83×) | 0.186 s (1.79×) | — | 0.090 s (0.87×) |
| expr | 0.131 s | 0.084 s (0.64×) | 0.294 s (2.24×) | — | 0.139 s (1.06×) |
| fenwick | 0.117 s | 0.111 s (0.95×) | 0.062 s (0.53×) | — | 0.050 s (0.43×) |
| fft | 0.169 s | 0.162 s (0.96×) | 0.792 s (4.70×) | — | 0.499 s (2.96×) |
| fib | 0.081 s | 0.084 s (1.04×) | 0.083 s (1.03×) | 0.033 s (0.41×) | 0.039 s (0.48×) |
| fibmod | 0.239 s | 0.240 s (1.00×) | 0.194 s (0.81×) | — | 0.064 s (0.27×) |
| filters | 0.130 s | 0.100 s (0.77×) | 0.227 s (1.75×) | 0.096 s (0.74×) | 0.107 s (0.82×) |
| flood | 0.072 s | 0.097 s (1.34×) | 0.147 s (2.02×) | — | 0.149 s (2.06×) |
| floyd | 0.162 s | 0.045 s (0.28×) | 1.178 s (7.26×) | — | 0.836 s (5.15×) |
| fnv1a | 0.013 s | 0.013 s (1.02×) | 0.027 s (2.03×) | — | 0.031 s (2.37×) |
| gauss | 0.067 s | 0.070 s (1.04×) | 0.800 s (11.91×) | — | 0.548 s (8.15×) |
| hashmap | 0.068 s | 0.076 s (1.12×) | 0.096 s (1.42×) | — | 0.070 s (1.03×) |
| heap | 0.083 s | 0.105 s (1.26×) | 0.112 s (1.35×) | — | 0.118 s (1.42×) |
| heat | 0.077 s | 0.348 s (4.55×) | 1.329 s (17.37×) | — | 1.049 s (13.70×) |
| histeq | 0.040 s | 0.036 s (0.88×) | 0.132 s (3.26×) | — | 0.081 s (2.01×) |
| http | — | 0.626 s | 0.566 s | — | 0.379 s |
| http_echo | — | 0.718 s | 0.727 s | — | 0.576 s |
| http_parse | 0.132 s | 0.043 s (0.32×) | 0.281 s (2.13×) | — | 0.242 s (1.83×) |
| http_route | — | 0.644 s | 0.753 s | — | 0.564 s |
| huffman | 0.006 s | 0.006 s (0.99×) | 0.058 s (9.89×) | — | 0.055 s (9.36×) |
| hull | 0.279 s | 0.083 s (0.30×) | 0.098 s (0.35×) | — | 0.091 s (0.33×) |
| ini | 0.084 s | 0.089 s (1.05×) | 0.306 s (3.63×) | — | 0.185 s (2.20×) |
| integral | 0.103 s | 0.107 s (1.04×) | 0.354 s (3.45×) | — | 0.193 s (1.87×) |
| intervals | 0.226 s | 0.067 s (0.30×) | 0.051 s (0.22×) | — | 0.043 s (0.19×) |
| ising | 0.132 s | 0.121 s (0.92×) | 0.267 s (2.02×) | — | 0.134 s (1.01×) |
| json | 0.413 s | 0.273 s (0.66×) | 0.192 s (0.46×) | — | 0.173 s (0.42×) |
| kmeans | 0.557 s | 0.596 s (1.07×) | 0.629 s (1.13×) | — | 0.313 s (0.56×) |
| kmp | 0.078 s | 0.034 s (0.43×) | 0.202 s (2.59×) | — | 0.129 s (1.66×) |
| knapsack | 0.086 s | 0.087 s (1.01×) | 0.176 s (2.03×) | — | 0.153 s (1.77×) |
| knight | 0.317 s | 0.445 s (1.40×) | 0.576 s (1.82×) | — | 0.263 s (0.83×) |
| langton | 0.193 s | 0.185 s (0.96×) | 0.149 s (0.77×) | — | 0.151 s (0.78×) |
| lcs | 0.196 s | 0.229 s (1.17×) | 0.468 s (2.39×) | — | 0.597 s (3.05×) |
| levenshtein | 0.107 s | 0.059 s (0.55×) | 0.215 s (2.02×) | — | 0.172 s (1.61×) |
| life | 0.440 s | 0.620 s (1.41×) | 1.869 s (4.25×) | — | 0.821 s (1.87×) |
| lis | 0.210 s | 0.194 s (0.92×) | 0.193 s (0.92×) | — | 0.203 s (0.97×) |
| lisp | 0.120 s | 0.102 s (0.85×) | 0.332 s (2.76×) | — | 0.163 s (1.35×) |
| lru | 0.025 s | 0.025 s (1.02×) | 0.049 s (1.98×) | — | 0.051 s (2.05×) |
| lz77 | 0.005 s | 0.006 s (1.20×) | 0.024 s (5.00×) | — | 0.020 s (4.32×) |
| lzw | 0.033 s | 0.035 s (1.04×) | 0.052 s (1.58×) | — | 0.053 s (1.60×) |
| manacher | 0.032 s | 0.035 s (1.09×) | 0.036 s (1.11×) | — | 0.040 s (1.23×) |
| mandelbrot | 0.419 s | 0.443 s (1.06×) | 0.145 s (0.35×) | 0.130 s (0.31×) | 0.051 s (0.12×) |
| markdown | 0.129 s | 0.189 s (1.47×) | 0.595 s (4.63×) | — | 0.279 s (2.17×) |
| matchain | 0.016 s | 0.018 s (1.14×) | 0.043 s (2.74×) | — | 0.029 s (1.86×) |
| matmul | 0.081 s | 0.085 s (1.05×) | 0.053 s (0.65×) | 0.261 s (3.21×) | 0.031 s (0.39×) |
| maze | 0.014 s | 0.020 s (1.48×) | 0.021 s (1.52×) | — | 0.021 s (1.52×) |
| md5 | 0.020 s | 0.023 s (1.18×) | 0.028 s (1.38×) | — | 0.027 s (1.33×) |
| millerrabin | 0.442 s | 0.501 s (1.13×) | 0.765 s (1.73×) | — | 0.230 s (0.52×) |
| montecarlo | 0.059 s | 0.060 s (1.02×) | 0.063 s (1.07×) | — | 0.032 s (0.54×) |
| mst | 0.136 s | 0.048 s (0.35×) | 0.054 s (0.39×) | — | 0.061 s (0.45×) |
| murmur3 | 0.007 s | 0.008 s (1.07×) | 0.022 s (3.03×) | — | 0.029 s (4.05×) |
| nbody | 0.066 s | 0.073 s (1.12×) | 0.044 s (0.67×) | — | 0.043 s (0.66×) |
| nqueens | 0.960 s | 0.955 s (1.00×) | 0.967 s (1.01×) | — | 0.366 s (0.38×) |
| numparse | 0.162 s | 0.252 s (1.56×) | 0.394 s (2.44×) | — | 0.243 s (1.51×) |
| pagerank | 0.088 s | 0.034 s (0.39×) | 0.097 s (1.11×) | — | 0.075 s (0.86×) |
| partitions | 0.057 s | 0.054 s (0.94×) | 0.060 s (1.06×) | — | 0.061 s (1.07×) |
| paths | 0.047 s | 0.049 s (1.05×) | 0.072 s (1.55×) | 0.029 s (0.62×) | 0.073 s (1.57×) |
| pip | 0.274 s | 0.368 s (1.34×) | 0.307 s (1.12×) | — | 0.158 s (0.58×) |
| polyeval | 0.105 s | 0.105 s (1.00×) | 0.119 s (1.13×) | — | 0.046 s (0.44×) |
| prefix_sum | 0.166 s | 0.344 s (2.08×) | 0.170 s (1.02×) | 0.107 s (0.65×) | 0.109 s (0.66×) |
| qoi | 0.019 s | 0.025 s (1.30×) | 0.093 s (4.87×) | 0.018 s (0.94×) | 0.060 s (3.13×) |
| radix | 0.071 s | 0.073 s (1.03×) | 0.186 s (2.64×) | — | 0.203 s (2.88×) |
| randwalk | 0.059 s | 0.061 s (1.02×) | 0.083 s (1.39×) | — | 0.041 s (0.69×) |
| rangemin | 0.168 s | 0.170 s (1.02×) | 0.437 s (2.60×) | — | 0.347 s (2.07×) |
| records | 0.015 s | 0.075 s (4.92×) | 0.067 s (4.43×) | 0.043 s (2.84×) | 0.046 s (3.04×) |
| regex | 0.036 s | 0.044 s (1.21×) | 0.082 s (2.25×) | — | 0.042 s (1.16×) |
| rle | 0.012 s | 0.013 s (1.12×) | 0.201 s (17.03×) | — | 0.149 s (12.59×) |
| roman | 0.052 s | 0.146 s (2.80×) | 0.290 s (5.56×) | — | 0.133 s (2.55×) |
| rotate | 0.127 s | 0.159 s (1.25×) | 0.466 s (3.66×) | — | 0.270 s (2.12×) |
| rule110 | 0.243 s | 0.264 s (1.09×) | 1.414 s (5.82×) | — | 0.742 s (3.06×) |
| sandpile | 0.102 s | 0.566 s (5.57×) | 0.538 s (5.29×) | — | 0.480 s (4.73×) |
| scale | 0.307 s | 0.342 s (1.11×) | 0.448 s (1.46×) | 0.250 s (0.81×) | 0.228 s (0.74×) |
| segments | 0.057 s | 0.058 s (1.03×) | 0.079 s (1.40×) | — | 0.041 s (0.71×) |
| select | 0.579 s | 0.660 s (1.14×) | 1.261 s (2.18×) | — | 0.728 s (1.26×) |
| semver | 0.241 s | 0.259 s (1.08×) | 0.449 s (1.87×) | — | 0.243 s (1.01×) |
| sha1 | 0.010 s | 0.012 s (1.18×) | 0.025 s (2.49×) | — | 0.025 s (2.45×) |
| sha256 | 0.009 s | 0.010 s (1.15×) | 0.023 s (2.59×) | — | 0.022 s (2.55×) |
| shuffle | 0.114 s | 0.127 s (1.12×) | 0.188 s (1.65×) | — | 0.208 s (1.83×) |
| sieve | 0.106 s | 0.120 s (1.13×) | 0.402 s (3.78×) | — | 0.205 s (1.93×) |
| siphash | 0.026 s | 0.026 s (0.99×) | 0.014 s (0.54×) | — | 0.011 s (0.44×) |
| sort | 1.132 s | 0.150 s (0.13×) | 0.100 s (0.09×) | 0.086 s (0.08×) | 0.095 s (0.08×) |
| soundex | 0.166 s | 0.190 s (1.14×) | 0.633 s (3.82×) | — | 0.281 s (1.70×) |
| sudoku | 0.203 s | 0.233 s (1.15×) | 0.427 s (2.11×) | — | 0.289 s (1.43×) |
| sum_of_squares | 0.012 s | 0.020 s (1.69×) | 0.016 s (1.30×) | 0.013 s (1.09×) | 0.011 s (0.92×) |
| template | 0.077 s | 0.137 s (1.77×) | 0.288 s (3.72×) | — | 0.162 s (2.09×) |
| tokenize | 0.050 s | 0.026 s (0.51×) | 0.203 s (4.07×) | — | 0.098 s (1.97×) |
| topo | 0.024 s | 0.036 s (1.50×) | 0.091 s (3.80×) | — | 0.076 s (3.18×) |
| totient | 0.175 s | 0.178 s (1.02×) | 0.249 s (1.42×) | — | 0.265 s (1.51×) |
| traffic | 0.067 s | 0.612 s (9.17×) | 0.996 s (14.93×) | — | 0.651 s (9.75×) |
| translit | 0.016 s | 0.023 s (1.46×) | 0.207 s (13.10×) | — | 0.149 s (9.43×) |
| tree | 0.798 s | 0.885 s (1.11×) | 0.229 s (0.29×) | 0.554 s (0.69×) | 0.166 s (0.21×) |
| trie | 0.020 s | 0.038 s (1.88×) | 0.059 s (2.91×) | — | 0.054 s (2.66×) |
| tsp | 0.174 s | 0.228 s (1.31×) | 0.641 s (3.68×) | — | 0.447 s (2.57×) |
| ui | — | — | 0.075 s | — | 0.052 s |
| url | 0.154 s | 0.065 s (0.42×) | 0.539 s (3.51×) | — | 0.266 s (1.73×) |
| utf8 | 0.050 s | 0.055 s (1.10×) | 0.153 s (3.09×) | — | 0.063 s (1.26×) |
| varint | 0.031 s | 0.038 s (1.22×) | 0.086 s (2.73×) | — | 0.084 s (2.67×) |
| vm | 0.010 s | 0.014 s (1.30×) | 0.038 s (3.66×) | — | 0.038 s (3.67×) |
| wordfreq | 0.083 s | 0.041 s (0.49×) | 0.312 s (3.74×) | — | 0.196 s (2.36×) |
| wordwrap | 0.046 s | 0.168 s (3.64×) | 0.193 s (4.18×) | — | 0.144 s (3.13×) |
| xmltags | 0.057 s | 0.035 s (0.62×) | 0.251 s (4.40×) | — | 0.157 s (2.75×) |
| xxhash32 | 0.006 s | 0.006 s (1.05×) | 0.022 s (3.83×) | — | 0.027 s (4.81×) |
| xxhash64 | 0.005 s | 0.006 s (1.10×) | 0.010 s (1.84×) | — | 0.010 s (1.82×) |
| zalgo | 0.015 s | 0.021 s (1.34×) | 0.027 s (1.73×) | — | 0.030 s (1.95×) |
| Benchmark | Limited by | C | Rust | Mimic, 1 core | Rust + Rayon, all cores | Mimic, all cores |
|---|---|---|---|---|---|---|
| mandelbrot | compute | 3% | 3% | 8% | 5% | 12% |
| matmul | compute | 18% | 18% | 28% | 3% | 24% |
| prefix_sum | memory | 11% | 5% | 11% | 16% | 16% |

### The whole corpus on CI machines (0.4.2, 2026-11-24)

All 130 benchmarks of the corpus on GitHub's CI machines, run [45273951342](https://github.com/mimiccodes/mimic/actions/runs/45273951342): best of 5 runs after a warm-up; each ratio is to C (below 1.0 is faster than C). C and Rust run their sequential versions on one core; Rust + Rayon is the parallel Rust version, where there is one.

Against 0.4.1 (the same machines, [phase pages](https://github.com/mimiccodes/mimic/tree/bench/phases/0.4.1)), Mimic's ratio to C, geometric mean over every benchmark measured in both:

| System | 0.4.1, 1 core | 0.4.2, 1 core | 0.4.1, all cores | 0.4.2, all cores |
|---|---|---|---|---|
| Linux x86-64 | 2.73× | 2.58× | 1.71× | 1.61× |
| macOS arm64 | 2.37× | 2.30× | 1.49× | 1.45× |
| Windows x86-64 | 2.54× | 2.38× | 1.74× | 1.66× |

Faster on one core on all three systems by more than 10%: `sudoku` 1.77×, `lru` 1.75×, `chacha20` 1.64×, `tokenize` 1.52×, `vm` 1.50×, `lz77` 1.49×, `hull` 1.45×, `dither` 1.31×, `paths` 1.31× (times faster, geometric mean of the three).
Slower on all three by more than 10%: none.

**Linux x86-64** (AMD EPYC 7763 64-Core Processor, Linux 7.0.0-1017-azure, 4 cores, load average 1.5 at the end)

| Benchmark | C | Rust | Mimic, 1 core | Rust + Rayon, all cores | Mimic, all cores |
|---|---|---|---|---|---|
| adler32 | 0.034 s | 0.034 s (0.99×) | 0.073 s (2.14×) | — | 0.055 s (1.61×) |
| aho | 0.026 s | 0.025 s (0.98×) | 0.283 s (10.89×) | — | 0.183 s (7.05×) |
| anagram | 0.073 s | 0.063 s (0.86×) | 0.304 s (4.15×) | — | 0.165 s (2.26×) |
| base32 | 0.017 s | 0.035 s (2.04×) | 0.047 s (2.71×) | — | 0.023 s (1.35×) |
| base64 | 0.019 s | 0.022 s (1.13×) | 0.127 s (6.62×) | — | 0.064 s (3.35×) |
| bellman | 0.020 s | 0.023 s (1.17×) | 0.084 s (4.21×) | — | 0.050 s (2.50×) |
| bfs | 0.024 s | 0.037 s (1.55×) | 0.195 s (8.07×) | — | 0.173 s (7.16×) |
| bigfact | 0.203 s | 0.194 s (0.95×) | 0.230 s (1.13×) | — | 0.230 s (1.13×) |
| bigmul | 0.225 s | 0.224 s (1.00×) | 0.784 s (3.49×) | — | 0.390 s (1.74×) |
| bipartite | 0.018 s | 0.037 s (2.09×) | 0.045 s (2.54×) | — | 0.031 s (1.77×) |
| bitpack | 0.059 s | 0.059 s (1.00×) | 0.112 s (1.88×) | — | 0.054 s (0.90×) |
| bitset | 0.044 s | 0.045 s (1.02×) | 0.045 s (1.03×) | — | 0.024 s (0.54×) |
| blackscholes | 1.438 s | 0.950 s (0.66×) | 1.508 s (1.05×) | — | 0.542 s (0.38×) |
| bloom | 0.041 s | 0.042 s (1.03×) | 0.102 s (2.47×) | — | 0.082 s (1.98×) |
| brainf | 0.027 s | 0.036 s (1.32×) | 0.541 s (19.93×) | — | 0.546 s (20.10×) |
| bsearch | 0.810 s | 0.670 s (0.83×) | 0.704 s (0.87×) | — | 0.226 s (0.28×) |
| bwt | 0.167 s | 0.057 s (0.34×) | 0.312 s (1.87×) | — | 0.119 s (0.71×) |
| catalan | 0.289 s | 0.273 s (0.94×) | 0.486 s (1.68×) | — | 0.559 s (1.93×) |
| chacha20 | 0.022 s | 0.026 s (1.19×) | 0.224 s (10.15×) | — | 0.146 s (6.60×) |
| coins | 0.184 s | 0.184 s (1.00×) | 0.397 s (2.16×) | — | 0.391 s (2.13×) |
| collatz | 0.428 s | 0.451 s (1.05×) | 0.858 s (2.00×) | — | 0.328 s (0.77×) |
| components | 0.018 s | 0.020 s (1.09×) | 0.022 s (1.23×) | — | 0.024 s (1.35×) |
| coprime | 0.425 s | 0.428 s (1.01×) | 0.548 s (1.29×) | — | 0.185 s (0.44×) |
| crc32 | 0.027 s | 0.027 s (1.01×) | 0.057 s (2.11×) | — | 0.039 s (1.44×) |
| crc64 | 0.027 s | 0.027 s (1.00×) | 0.028 s (1.04×) | — | 0.025 s (0.93×) |
| csv | 0.078 s | 0.062 s (0.79×) | 0.379 s (4.84×) | — | 0.198 s (2.53×) |
| dct | 0.153 s | 0.235 s (1.54×) | 0.483 s (3.16×) | — | 0.257 s (1.68×) |
| diff | 0.056 s | 0.065 s (1.17×) | 0.172 s (3.07×) | — | 0.078 s (1.40×) |
| dither | 0.176 s | 0.125 s (0.71×) | 0.513 s (2.91×) | — | 0.211 s (1.20×) |
| expr | 0.150 s | 0.103 s (0.69×) | 0.379 s (2.54×) | — | 0.176 s (1.18×) |
| fenwick | 0.074 s | 0.077 s (1.05×) | 0.099 s (1.34×) | — | 0.073 s (0.99×) |
| fft | 0.242 s | 0.239 s (0.99×) | 1.316 s (5.45×) | — | 0.675 s (2.80×) |
| fib | 0.112 s | 0.120 s (1.07×) | 0.101 s (0.90×) | 0.048 s (0.43×) | 0.046 s (0.41×) |
| fibmod | 0.335 s | 0.334 s (1.00×) | 0.286 s (0.85×) | — | 0.093 s (0.28×) |
| filters | 0.298 s | 0.282 s (0.95×) | 0.300 s (1.01×) | 0.155 s (0.52×) | 0.138 s (0.46×) |
| flood | 0.120 s | 0.121 s (1.01×) | 0.267 s (2.22×) | — | 0.253 s (2.11×) |
| floyd | 0.250 s | 0.169 s (0.68×) | 1.105 s (4.41×) | — | 0.589 s (2.35×) |
| fnv1a | 0.017 s | 0.017 s (1.00×) | 0.047 s (2.80×) | — | 0.029 s (1.75×) |
| gauss | 0.366 s | 0.355 s (0.97×) | 0.922 s (2.52×) | — | 0.492 s (1.34×) |
| hashmap | 0.086 s | 0.088 s (1.03×) | 0.142 s (1.65×) | — | 0.100 s (1.16×) |
| heap | 0.125 s | 0.139 s (1.11×) | 0.179 s (1.44×) | — | 0.178 s (1.43×) |
| heat | 0.313 s | 0.506 s (1.62×) | 1.742 s (5.57×) | — | 0.886 s (2.83×) |
| histeq | 0.085 s | 0.087 s (1.03×) | 0.319 s (3.77×) | — | 0.158 s (1.87×) |
| http | 0.368 s | 0.696 s (1.89×) | 0.473 s (1.29×) | — | 0.414 s (1.13×) |
| http_echo | 0.548 s | 1.028 s (1.88×) | 0.677 s (1.24×) | — | 0.618 s (1.13×) |
| http_parse | 0.072 s | 0.065 s (0.90×) | 0.463 s (6.46×) | — | 0.426 s (5.94×) |
| http_route | 0.523 s | 0.878 s (1.68×) | 0.696 s (1.33×) | — | 0.607 s (1.16×) |
| huffman | 0.004 s | 0.005 s (1.09×) | 0.070 s (15.73×) | — | 0.066 s (15.00×) |
| hull | 0.475 s | 0.134 s (0.28×) | 0.160 s (0.34×) | — | 0.126 s (0.26×) |
| ini | 0.068 s | 0.093 s (1.37×) | 0.459 s (6.73×) | — | 0.263 s (3.86×) |
| integral | 0.339 s | 0.339 s (1.00×) | 0.546 s (1.61×) | — | 0.208 s (0.61×) |
| intervals | 0.314 s | 0.113 s (0.36×) | 0.089 s (0.28×) | — | 0.056 s (0.18×) |
| ising | 0.186 s | 0.180 s (0.97×) | 0.282 s (1.52×) | — | 0.108 s (0.58×) |
| json | 0.329 s | 0.263 s (0.80×) | 0.314 s (0.95×) | — | 0.294 s (0.90×) |
| kmeans | 0.749 s | 0.486 s (0.65×) | 0.905 s (1.21×) | — | 0.409 s (0.55×) |
| kmp | 0.096 s | 0.063 s (0.66×) | 0.292 s (3.05×) | — | 0.179 s (1.87×) |
| knapsack | 0.127 s | 0.127 s (1.00×) | 0.255 s (2.01×) | — | 0.201 s (1.58×) |
| knight | 0.442 s | 0.689 s (1.56×) | 0.856 s (1.94×) | — | 0.416 s (0.94×) |
| langton | 0.146 s | 0.143 s (0.98×) | 0.180 s (1.23×) | — | 0.180 s (1.23×) |
| lcs | 0.557 s | 0.523 s (0.94×) | 1.023 s (1.84×) | — | 1.113 s (2.00×) |
| levenshtein | 0.131 s | 0.064 s (0.49×) | 0.617 s (4.70×) | — | 0.516 s (3.93×) |
| life | 0.599 s | 0.860 s (1.44×) | 2.285 s (3.82×) | — | 0.886 s (1.48×) |
| lis | 0.238 s | 0.218 s (0.92×) | 0.228 s (0.96×) | — | 0.227 s (0.96×) |
| lisp | 0.170 s | 0.132 s (0.78×) | 0.434 s (2.55×) | — | 0.201 s (1.18×) |
| lru | 0.033 s | 0.037 s (1.14×) | 0.078 s (2.37×) | — | 0.077 s (2.37×) |
| lz77 | 0.003 s | 0.003 s (1.23×) | 5.648 s (1999.59×) | — | 5.579 s (1975.08×) |
| lzw | 0.059 s | 0.060 s (1.02×) | 0.098 s (1.67×) | — | 0.079 s (1.35×) |
| manacher | 0.050 s | 0.052 s (1.02×) | 0.058 s (1.14×) | — | 0.046 s (0.92×) |
| mandelbrot | 0.578 s | 0.655 s (1.13×) | 0.446 s (0.77×) | 0.181 s (0.31×) | 0.183 s (0.32×) |
| markdown | 0.116 s | 0.184 s (1.59×) | 1.201 s (10.38×) | — | 0.563 s (4.87×) |
| matchain | 0.029 s | 0.029 s (0.98×) | 0.069 s (2.33×) | — | 0.049 s (1.67×) |
| matmul | 0.198 s | 0.198 s (1.00×) | 0.077 s (0.39×) | 0.410 s (2.07×) | 0.044 s (0.22×) |
| maze | 0.014 s | 0.021 s (1.47×) | 0.027 s (1.87×) | — | 0.026 s (1.82×) |
| md5 | 0.027 s | 0.027 s (0.99×) | 0.039 s (1.43×) | — | 0.034 s (1.25×) |
| millerrabin | 0.583 s | 0.674 s (1.16×) | 1.012 s (1.74×) | — | 0.294 s (0.51×) |
| montecarlo | 0.568 s | 0.585 s (1.03×) | 0.570 s (1.00×) | — | 0.239 s (0.42×) |
| mst | 0.186 s | 0.067 s (0.36×) | 0.073 s (0.39×) | — | 0.072 s (0.39×) |
| murmur3 | 0.009 s | 0.009 s (1.01×) | 0.040 s (4.56×) | — | 0.023 s (2.59×) |
| nbody | 0.100 s | 0.111 s (1.11×) | 0.067 s (0.67×) | — | 0.066 s (0.67×) |
| nqueens | 1.138 s | 1.131 s (0.99×) | 1.355 s (1.19×) | — | 0.456 s (0.40×) |
| numparse | 0.216 s | 0.310 s (1.44×) | 0.593 s (2.75×) | — | 0.386 s (1.79×) |
| pagerank | 0.112 s | 0.056 s (0.50×) | 0.139 s (1.24×) | — | 0.101 s (0.90×) |
| partitions | 0.112 s | 0.098 s (0.88×) | 0.102 s (0.92×) | — | 0.103 s (0.92×) |
| paths | 0.052 s | 0.057 s (1.09×) | 0.096 s (1.83×) | 0.037 s (0.70×) | 0.095 s (1.82×) |
| pip | 0.379 s | 0.325 s (0.86×) | 0.578 s (1.53×) | — | 0.281 s (0.74×) |
| polyeval | 0.141 s | 0.142 s (1.01×) | 0.197 s (1.40×) | — | 0.078 s (0.56×) |
| prefix_sum | 0.450 s | 0.490 s (1.09×) | 0.450 s (1.00×) | 0.261 s (0.58×) | 0.246 s (0.55×) |
| qoi | 0.027 s | 0.036 s (1.36×) | 0.382 s (14.29×) | 0.028 s (1.06×) | 0.238 s (8.92×) |
| radix | 0.139 s | 0.140 s (1.01×) | 0.417 s (2.99×) | — | 0.285 s (2.05×) |
| randwalk | 0.231 s | 0.230 s (1.00×) | 0.412 s (1.78×) | — | 0.184 s (0.80×) |
| rangemin | 0.289 s | 0.342 s (1.18×) | 1.300 s (4.50×) | — | 1.132 s (3.92×) |
| records | 0.026 s | 0.082 s (3.20×) | 0.086 s (3.35×) | 0.057 s (2.23×) | 0.051 s (1.99×) |
| regex | 0.053 s | 0.056 s (1.06×) | 0.123 s (2.32×) | — | 0.067 s (1.26×) |
| rle | 0.024 s | 0.025 s (1.03×) | 0.392 s (16.03×) | — | 0.253 s (10.32×) |
| roman | 0.072 s | 0.169 s (2.34×) | 0.473 s (6.55×) | — | 0.232 s (3.22×) |
| rotate | 0.270 s | 0.364 s (1.35×) | 0.860 s (3.19×) | — | 0.461 s (1.71×) |
| rule110 | 0.360 s | 0.591 s (1.64×) | 1.875 s (5.20×) | — | 1.025 s (2.84×) |
| sandpile | 0.285 s | 0.762 s (2.67×) | 0.733 s (2.57×) | — | 0.733 s (2.57×) |
| scale | 0.212 s | 0.493 s (2.33×) | 0.737 s (3.48×) | 0.347 s (1.64×) | 0.334 s (1.58×) |
| segments | 0.166 s | 0.157 s (0.95×) | 0.137 s (0.82×) | — | 0.069 s (0.41×) |
| select | 0.896 s | 1.306 s (1.46×) | 2.197 s (2.45×) | — | 1.207 s (1.35×) |
| semver | 0.317 s | 0.339 s (1.07×) | 0.953 s (3.01×) | — | 0.484 s (1.53×) |
| sha1 | 0.013 s | 0.014 s (1.10×) | 0.055 s (4.30×) | — | 0.053 s (4.16×) |
| sha256 | 0.010 s | 0.010 s (1.05×) | 0.094 s (9.36×) | — | 0.090 s (8.96×) |
| shuffle | 0.146 s | 0.152 s (1.04×) | 0.251 s (1.72×) | — | 0.225 s (1.54×) |
| sieve | 0.163 s | 0.186 s (1.14×) | 0.866 s (5.32×) | — | 0.436 s (2.68×) |
| siphash | 0.037 s | 0.037 s (1.02×) | 0.109 s (2.99×) | — | 0.061 s (1.67×) |
| sort | 0.900 s | 0.234 s (0.26×) | 0.218 s (0.24×) | 0.142 s (0.16×) | 0.135 s (0.15×) |
| soundex | 0.250 s | 0.168 s (0.67×) | 1.304 s (5.22×) | — | 0.610 s (2.44×) |
| sudoku | 0.245 s | 0.302 s (1.24×) | 0.759 s (3.10×) | — | 0.504 s (2.06×) |
| sum_of_squares | 0.031 s | 0.058 s (1.87×) | 0.032 s (1.02×) | 0.075 s (2.43×) | 0.016 s (0.51×) |
| template | 0.110 s | 0.166 s (1.51×) | 0.536 s (4.87×) | — | 0.307 s (2.79×) |
| tokenize | 0.040 s | 0.033 s (0.83×) | 0.346 s (8.72×) | — | 0.165 s (4.15×) |
| topo | 0.028 s | 0.034 s (1.19×) | 0.129 s (4.57×) | — | 0.104 s (3.67×) |
| totient | 0.192 s | 0.193 s (1.00×) | 0.250 s (1.30×) | — | 0.222 s (1.16×) |
| traffic | 0.444 s | 0.883 s (1.99×) | 1.510 s (3.40×) | — | 0.653 s (1.47×) |
| tree | 0.520 s | 0.616 s (1.19×) | 0.343 s (0.66×) | 0.477 s (0.92×) | 0.232 s (0.45×) |
| trie | 0.045 s | 0.035 s (0.79×) | 0.274 s (6.12×) | — | 0.230 s (5.14×) |
| tsp | 0.229 s | 0.306 s (1.34×) | 1.477 s (6.46×) | — | 0.668 s (2.92×) |
| ui | — | — | 0.093 s | — | 0.067 s |
| url | 0.095 s | 0.106 s (1.11×) | 1.062 s (11.16×) | — | 0.473 s (4.97×) |
| utf8 | 0.057 s | 0.068 s (1.19×) | 0.204 s (3.59×) | — | 0.078 s (1.37×) |
| varint | 0.071 s | 0.091 s (1.28×) | 0.192 s (2.70×) | — | 0.166 s (2.34×) |
| vm | 0.016 s | 0.022 s (1.38×) | 0.832 s (51.34×) | — | 0.836 s (51.59×) |
| wordfreq | 0.153 s | 0.056 s (0.37×) | 0.522 s (3.41×) | — | 0.291 s (1.90×) |
| wordwrap | 0.053 s | 0.206 s (3.90×) | 0.370 s (7.00×) | — | 0.260 s (4.92×) |
| xmltags | 0.070 s | 0.054 s (0.76×) | 0.425 s (6.03×) | — | 0.268 s (3.81×) |
| xxhash32 | 0.007 s | 0.007 s (1.02×) | 0.040 s (5.61×) | — | 0.023 s (3.18×) |
| xxhash64 | 0.007 s | 0.007 s (1.05×) | 0.010 s (1.50×) | — | 0.007 s (1.07×) |
| zalgo | 0.033 s | 0.039 s (1.20×) | 0.052 s (1.59×) | — | 0.036 s (1.11×) |

**macOS arm64** (Apple M1 (Virtual), Darwin 24.6.0, 3 cores, load average 1.7 at the end)

| Benchmark | C | Rust | Mimic, 1 core | Rust + Rayon, all cores | Mimic, all cores |
|---|---|---|---|---|---|
| adler32 | 0.033 s | 0.032 s (0.97×) | 0.077 s (2.36×) | — | 0.059 s (1.82×) |
| aho | 0.024 s | 0.022 s (0.94×) | 0.247 s (10.51×) | — | 0.163 s (6.93×) |
| anagram | 0.042 s | 0.058 s (1.37×) | 0.334 s (7.89×) | — | 0.163 s (3.85×) |
| base32 | 0.018 s | 0.028 s (1.55×) | 0.038 s (2.08×) | — | 0.019 s (1.06×) |
| base64 | 0.014 s | 0.014 s (0.97×) | 0.058 s (4.05×) | — | 0.043 s (3.02×) |
| bellman | 0.019 s | 0.019 s (1.00×) | 0.059 s (3.04×) | — | 0.038 s (1.97×) |
| bfs | 0.017 s | 0.026 s (1.55×) | 0.116 s (6.94×) | — | 0.117 s (6.98×) |
| bigfact | 0.325 s | 0.319 s (0.98×) | 0.906 s (2.79×) | — | 0.913 s (2.81×) |
| bigmul | 0.371 s | 0.378 s (1.02×) | 0.800 s (2.16×) | — | 0.373 s (1.00×) |
| bipartite | 0.027 s | 0.061 s (2.24×) | 0.061 s (2.26×) | — | 0.048 s (1.77×) |
| bitpack | 0.029 s | 0.032 s (1.09×) | 0.055 s (1.91×) | — | 0.034 s (1.17×) |
| bitset | 0.051 s | 0.052 s (1.02×) | 0.056 s (1.09×) | — | 0.027 s (0.52×) |
| blackscholes | 0.850 s | 0.927 s (1.09×) | 1.132 s (1.33×) | — | 0.356 s (0.42×) |
| bloom | 0.050 s | 0.062 s (1.23×) | 0.193 s (3.84×) | — | 0.157 s (3.13×) |
| brainf | 0.020 s | 0.024 s (1.18×) | 0.613 s (30.18×) | — | 0.654 s (32.18×) |
| bsearch | 0.770 s | 0.710 s (0.92×) | 0.862 s (1.12×) | — | 0.206 s (0.27×) |
| bwt | 0.186 s | 0.054 s (0.29×) | 0.294 s (1.58×) | — | 0.104 s (0.56×) |
| catalan | 0.224 s | 0.259 s (1.16×) | 0.412 s (1.84×) | — | 0.480 s (2.15×) |
| chacha20 | 0.026 s | 0.026 s (1.01×) | 0.181 s (6.91×) | — | 0.088 s (3.36×) |
| coins | 0.163 s | 0.168 s (1.03×) | 0.576 s (3.53×) | — | 0.570 s (3.49×) |
| collatz | 0.572 s | 0.579 s (1.01×) | 1.230 s (2.15×) | — | 0.419 s (0.73×) |
| components | 0.018 s | 0.019 s (1.03×) | 0.027 s (1.46×) | — | 0.026 s (1.41×) |
| coprime | 0.472 s | 0.405 s (0.86×) | 0.489 s (1.04×) | — | 0.181 s (0.38×) |
| crc32 | 0.031 s | 0.029 s (0.92×) | 0.036 s (1.14×) | — | 0.040 s (1.27×) |
| crc64 | 0.032 s | 0.029 s (0.92×) | 0.029 s (0.91×) | — | 0.028 s (0.88×) |
| csv | 0.081 s | 0.059 s (0.72×) | 0.333 s (4.10×) | — | 0.148 s (1.82×) |
| dct | 0.188 s | 0.239 s (1.27×) | 0.360 s (1.91×) | — | 0.158 s (0.84×) |
| diff | 0.054 s | 0.071 s (1.31×) | 0.149 s (2.75×) | — | 0.059 s (1.09×) |
| dither | 0.166 s | 0.169 s (1.02×) | 0.415 s (2.50×) | — | 0.183 s (1.10×) |
| expr | 0.098 s | 0.105 s (1.08×) | 0.359 s (3.67×) | — | 0.146 s (1.50×) |
| fenwick | 0.088 s | 0.090 s (1.03×) | 0.169 s (1.93×) | — | 0.142 s (1.62×) |
| fft | 0.167 s | 0.165 s (0.99×) | 0.894 s (5.36×) | — | 0.583 s (3.49×) |
| fib | 0.140 s | 0.159 s (1.14×) | 0.132 s (0.94×) | 0.063 s (0.45×) | 0.054 s (0.38×) |
| fibmod | 0.318 s | 0.328 s (1.03×) | 0.298 s (0.94×) | — | 0.120 s (0.38×) |
| filters | 0.180 s | 0.189 s (1.05×) | 0.257 s (1.43×) | 0.114 s (0.63×) | 0.110 s (0.61×) |
| flood | 0.098 s | 0.100 s (1.02×) | 0.204 s (2.10×) | — | 0.232 s (2.38×) |
| floyd | 0.323 s | 0.147 s (0.46×) | 0.918 s (2.84×) | — | 0.597 s (1.85×) |
| fnv1a | 0.018 s | 0.020 s (1.11×) | 0.022 s (1.23×) | — | 0.023 s (1.26×) |
| gauss | 0.201 s | 0.193 s (0.96×) | 0.718 s (3.57×) | — | 0.569 s (2.83×) |
| hashmap | 0.064 s | 0.063 s (0.99×) | 0.107 s (1.68×) | — | 0.088 s (1.38×) |
| heap | 0.133 s | 0.149 s (1.12×) | 0.234 s (1.76×) | — | 0.222 s (1.67×) |
| heat | 0.631 s | 0.601 s (0.95×) | 1.452 s (2.30×) | — | 0.878 s (1.39×) |
| histeq | 0.110 s | 0.117 s (1.06×) | 0.288 s (2.61×) | — | 0.136 s (1.23×) |
| http | 0.352 s | 0.605 s (1.72×) | 0.519 s (1.47×) | — | 0.474 s (1.35×) |
| http_echo | 0.705 s | 0.982 s (1.39×) | 0.896 s (1.27×) | — | 0.640 s (0.91×) |
| http_parse | 0.085 s | 0.055 s (0.65×) | 0.332 s (3.93×) | — | 0.297 s (3.51×) |
| http_route | 0.580 s | 0.848 s (1.46×) | 0.900 s (1.55×) | — | 0.731 s (1.26×) |
| huffman | 0.006 s | 0.006 s (1.06×) | 0.065 s (11.21×) | — | 0.069 s (11.87×) |
| hull | 0.251 s | 0.096 s (0.38×) | 0.104 s (0.41×) | — | 0.094 s (0.38×) |
| ini | 0.083 s | 0.082 s (0.99×) | 0.315 s (3.80×) | — | 0.188 s (2.27×) |
| integral | 0.220 s | 0.225 s (1.03×) | 0.305 s (1.39×) | — | 0.152 s (0.69×) |
| intervals | 0.211 s | 0.072 s (0.34×) | 0.052 s (0.24×) | — | 0.042 s (0.20×) |
| ising | 0.171 s | 0.169 s (0.99×) | 0.130 s (0.76×) | — | 0.095 s (0.56×) |
| json | 0.245 s | 0.155 s (0.63×) | 0.215 s (0.88×) | — | 0.188 s (0.77×) |
| kmeans | 0.668 s | 0.489 s (0.73×) | 0.689 s (1.03×) | — | 0.536 s (0.80×) |
| kmp | 0.101 s | 0.092 s (0.91×) | 0.224 s (2.22×) | — | 0.138 s (1.37×) |
| knapsack | 0.096 s | 0.099 s (1.04×) | 0.228 s (2.38×) | — | 0.197 s (2.06×) |
| knight | 0.333 s | 0.559 s (1.68×) | 0.852 s (2.56×) | — | 0.388 s (1.17×) |
| langton | 0.134 s | 0.136 s (1.01×) | 0.275 s (2.06×) | — | 0.277 s (2.07×) |
| lcs | 0.901 s | 0.808 s (0.90×) | 0.892 s (0.99×) | — | 0.841 s (0.93×) |
| levenshtein | 0.051 s | 0.065 s (1.27×) | 0.361 s (7.02×) | — | 0.299 s (5.82×) |
| life | 0.536 s | 0.795 s (1.48×) | 1.430 s (2.67×) | — | 0.537 s (1.00×) |
| lis | 0.187 s | 0.093 s (0.50×) | 0.101 s (0.54×) | — | 0.101 s (0.54×) |
| lisp | 0.130 s | 0.102 s (0.79×) | 0.340 s (2.61×) | — | 0.138 s (1.06×) |
| lru | 0.027 s | 0.029 s (1.08×) | 0.071 s (2.67×) | — | 0.072 s (2.71×) |
| lz77 | 0.003 s | 0.004 s (1.25×) | 1.165 s (341.48×) | — | 1.270 s (372.12×) |
| lzw | 0.049 s | 0.043 s (0.90×) | 0.088 s (1.82×) | — | 0.083 s (1.71×) |
| manacher | 0.043 s | 0.040 s (0.93×) | 0.040 s (0.94×) | — | 0.040 s (0.93×) |
| mandelbrot | 0.731 s | 0.706 s (0.97×) | 0.463 s (0.63×) | 0.256 s (0.35×) | 0.176 s (0.24×) |
| markdown | 0.120 s | 0.172 s (1.43×) | 0.974 s (8.10×) | — | 0.487 s (4.04×) |
| matchain | 0.020 s | 0.022 s (1.11×) | 0.049 s (2.46×) | — | 0.047 s (2.37×) |
| matmul | 0.192 s | 0.192 s (1.00×) | 0.036 s (0.19×) | 0.302 s (1.57×) | 0.032 s (0.17×) |
| maze | 0.011 s | 0.020 s (1.74×) | 0.022 s (2.00×) | — | 0.023 s (2.03×) |
| md5 | 0.036 s | 0.032 s (0.89×) | 0.038 s (1.04×) | — | 0.034 s (0.95×) |
| millerrabin | 0.496 s | 0.513 s (1.03×) | 1.176 s (2.37×) | — | 0.440 s (0.89×) |
| montecarlo | 0.299 s | 0.227 s (0.76×) | 0.298 s (0.99×) | — | 0.104 s (0.35×) |
| mst | 0.128 s | 0.047 s (0.37×) | 0.051 s (0.40×) | — | 0.053 s (0.41×) |
| murmur3 | 0.008 s | 0.009 s (1.04×) | 0.015 s (1.79×) | — | 0.012 s (1.49×) |
| nbody | 0.041 s | 0.053 s (1.29×) | 0.040 s (0.97×) | — | 0.040 s (0.97×) |
| nqueens | 1.003 s | 1.008 s (1.00×) | 1.049 s (1.05×) | — | 0.364 s (0.36×) |
| numparse | 0.185 s | 0.207 s (1.12×) | 0.407 s (2.20×) | — | 0.242 s (1.31×) |
| pagerank | 0.075 s | 0.035 s (0.47×) | 0.071 s (0.94×) | — | 0.048 s (0.64×) |
| partitions | 0.063 s | 0.055 s (0.87×) | 0.060 s (0.94×) | — | 0.061 s (0.96×) |
| paths | 0.046 s | 0.048 s (1.06×) | 0.080 s (1.76×) | 0.030 s (0.67×) | 0.078 s (1.72×) |
| pip | 0.393 s | 0.512 s (1.30×) | 0.598 s (1.52×) | — | 0.215 s (0.55×) |
| polyeval | 0.104 s | 0.125 s (1.20×) | 0.221 s (2.11×) | — | 0.080 s (0.77×) |
| prefix_sum | 0.122 s | 0.233 s (1.90×) | 0.115 s (0.94×) | 0.080 s (0.65×) | 0.070 s (0.57×) |
| qoi | 0.022 s | 0.026 s (1.20×) | 0.262 s (12.17×) | 0.015 s (0.70×) | 0.161 s (7.48×) |
| radix | 0.067 s | 0.070 s (1.05×) | 0.406 s (6.10×) | — | 0.348 s (5.21×) |
| randwalk | 0.257 s | 0.258 s (1.00×) | 0.531 s (2.07×) | — | 0.191 s (0.74×) |
| rangemin | 0.153 s | 0.159 s (1.04×) | 0.359 s (2.35×) | — | 0.246 s (1.61×) |
| records | 0.013 s | 0.035 s (2.73×) | 0.026 s (2.06×) | 0.029 s (2.28×) | 0.017 s (1.35×) |
| regex | 0.061 s | 0.066 s (1.08×) | 0.118 s (1.93×) | — | 0.056 s (0.92×) |
| rle | 0.018 s | 0.019 s (1.06×) | 0.238 s (13.06×) | — | 0.121 s (6.64×) |
| roman | 0.058 s | 0.118 s (2.03×) | 0.334 s (5.72×) | — | 0.139 s (2.38×) |
| rotate | 0.229 s | 0.375 s (1.64×) | 0.469 s (2.05×) | — | 0.199 s (0.87×) |
| rule110 | 0.418 s | 0.480 s (1.15×) | 0.873 s (2.09×) | — | 0.327 s (0.78×) |
| sandpile | 0.502 s | 0.640 s (1.28×) | 0.580 s (1.16×) | — | 0.580 s (1.16×) |
| scale | 0.167 s | 0.274 s (1.64×) | 0.379 s (2.27×) | 0.137 s (0.82×) | 0.137 s (0.82×) |
| segments | 0.111 s | 0.164 s (1.48×) | 0.101 s (0.92×) | — | 0.038 s (0.34×) |
| select | 0.700 s | 0.739 s (1.06×) | 1.252 s (1.79×) | — | 0.654 s (0.93×) |
| semver | 0.254 s | 0.227 s (0.89×) | 0.774 s (3.05×) | — | 0.317 s (1.25×) |
| sha1 | 0.022 s | 0.023 s (1.05×) | 0.045 s (2.10×) | — | 0.043 s (1.97×) |
| sha256 | 0.013 s | 0.014 s (1.07×) | 0.120 s (8.92×) | — | 0.121 s (9.01×) |
| shuffle | 0.082 s | 0.088 s (1.07×) | 0.247 s (3.00×) | — | 0.246 s (2.99×) |
| sieve | 0.193 s | 0.241 s (1.25×) | 0.680 s (3.53×) | — | 0.238 s (1.23×) |
| siphash | 0.035 s | 0.035 s (1.00×) | 0.105 s (3.03×) | — | 0.046 s (1.34×) |
| sort | 1.001 s | 0.157 s (0.16×) | 0.092 s (0.09×) | 0.115 s (0.12×) | 0.059 s (0.06×) |
| soundex | 0.183 s | 0.150 s (0.82×) | 1.007 s (5.50×) | — | 0.377 s (2.06×) |
| sudoku | 0.261 s | 0.245 s (0.94×) | 0.836 s (3.21×) | — | 0.523 s (2.01×) |
| sum_of_squares | 0.028 s | 0.043 s (1.53×) | 0.029 s (1.01×) | 0.028 s (0.99×) | 0.012 s (0.41×) |
| template | 0.099 s | 0.158 s (1.60×) | 0.434 s (4.38×) | — | 0.209 s (2.11×) |
| tokenize | 0.037 s | 0.032 s (0.85×) | 0.290 s (7.76×) | — | 0.131 s (3.51×) |
| topo | 0.021 s | 0.030 s (1.48×) | 0.074 s (3.60×) | — | 0.058 s (2.83×) |
| totient | 0.159 s | 0.144 s (0.91×) | 0.379 s (2.39×) | — | 0.373 s (2.35×) |
| traffic | 0.258 s | 0.286 s (1.11×) | 0.486 s (1.89×) | — | 0.234 s (0.91×) |
| tree | 0.302 s | 0.342 s (1.13×) | 0.186 s (0.62×) | 0.197 s (0.65×) | 0.098 s (0.33×) |
| trie | 0.019 s | 0.025 s (1.29×) | 0.188 s (9.72×) | — | 0.174 s (8.99×) |
| tsp | 0.143 s | 0.270 s (1.89×) | 0.589 s (4.13×) | — | 0.222 s (1.55×) |
| ui | — | — | 0.065 s | — | 0.043 s |
| url | 0.100 s | 0.083 s (0.84×) | 0.887 s (8.91×) | — | 0.320 s (3.22×) |
| utf8 | 0.049 s | 0.057 s (1.17×) | 0.154 s (3.16×) | — | 0.057 s (1.18×) |
| varint | 0.036 s | 0.044 s (1.22×) | 0.114 s (3.20×) | — | 0.103 s (2.88×) |
| vm | 0.015 s | 0.015 s (1.04×) | 0.662 s (45.50×) | — | 0.668 s (45.90×) |
| wordfreq | 0.076 s | 0.048 s (0.63×) | 0.435 s (5.71×) | — | 0.209 s (2.75×) |
| wordwrap | 0.051 s | 0.121 s (2.37×) | 0.239 s (4.69×) | — | 0.157 s (3.08×) |
| xmltags | 0.069 s | 0.045 s (0.65×) | 0.331 s (4.78×) | — | 0.177 s (2.55×) |
| xxhash32 | 0.007 s | 0.008 s (1.12×) | 0.014 s (1.98×) | — | 0.012 s (1.76×) |
| xxhash64 | 0.006 s | 0.006 s (1.01×) | 0.008 s (1.46×) | — | 0.007 s (1.30×) |
| zalgo | 0.021 s | 0.025 s (1.21×) | 0.034 s (1.65×) | — | 0.028 s (1.37×) |

**Windows x86-64** (AMD64 Family 25 Model 1 Stepping 1, AuthenticAMD, Windows 2025Server, 4 cores, load average 0.0 at the end)

| Benchmark | C | Rust | Mimic, 1 core | Rust + Rayon, all cores | Mimic, all cores |
|---|---|---|---|---|---|
| adler32 | 0.036 s | 0.036 s (1.00×) | 0.060 s (1.65×) | — | 0.070 s (1.94×) |
| aho | 0.036 s | 0.036 s (1.00×) | 0.317 s (8.79×) | — | 0.211 s (5.84×) |
| anagram | 0.063 s | 0.074 s (1.17×) | 0.395 s (6.26×) | — | 0.222 s (3.52×) |
| base32 | 0.019 s | 0.038 s (1.94×) | 0.049 s (2.53×) | — | 0.035 s (1.78×) |
| base64 | 0.019 s | 0.023 s (1.18×) | 0.082 s (4.20×) | — | 0.081 s (4.18×) |
| bellman | 0.027 s | 0.025 s (0.94×) | 0.093 s (3.45×) | — | 0.061 s (2.26×) |
| bfs | 0.028 s | 0.036 s (1.31×) | 0.173 s (6.21×) | — | 0.168 s (6.04×) |
| bigfact | 0.203 s | 0.204 s (1.00×) | 0.218 s (1.07×) | — | 0.217 s (1.07×) |
| bigmul | 0.211 s | 0.212 s (1.00×) | 0.800 s (3.80×) | — | 0.416 s (1.98×) |
| bipartite | 0.027 s | 0.070 s (2.62×) | 0.054 s (2.03×) | — | 0.047 s (1.75×) |
| bitpack | 0.038 s | 0.038 s (1.00×) | 0.072 s (1.89×) | — | 0.068 s (1.78×) |
| bitset | 0.046 s | 0.047 s (1.03×) | 0.052 s (1.14×) | — | 0.035 s (0.76×) |
| blackscholes | 1.324 s | 0.964 s (0.73×) | 1.576 s (1.19×) | — | 0.590 s (0.45×) |
| bloom | 0.054 s | 0.056 s (1.04×) | 0.108 s (2.00×) | — | 0.104 s (1.93×) |
| brainf | 0.047 s | 0.033 s (0.70×) | 0.598 s (12.78×) | — | 0.600 s (12.82×) |
| bsearch | 0.822 s | 0.681 s (0.83×) | 0.680 s (0.83×) | — | 0.216 s (0.26×) |
| bwt | 0.226 s | 0.085 s (0.37×) | 0.326 s (1.44×) | — | 0.141 s (0.63×) |
| catalan | 0.296 s | 0.281 s (0.95×) | 0.282 s (0.95×) | — | 0.461 s (1.56×) |
| chacha20 | 0.029 s | 0.031 s (1.06×) | 0.205 s (7.07×) | — | 0.132 s (4.56×) |
| coins | 0.180 s | 0.180 s (1.00×) | 0.479 s (2.66×) | — | 0.475 s (2.64×) |
| collatz | 0.444 s | 0.459 s (1.03×) | 0.864 s (1.95×) | — | 0.383 s (0.86×) |
| components | 0.023 s | 0.024 s (1.04×) | 0.031 s (1.36×) | — | 0.039 s (1.72×) |
| coprime | 0.433 s | 0.432 s (1.00×) | 0.514 s (1.19×) | — | 0.189 s (0.44×) |
| crc32 | 0.031 s | 0.031 s (1.00×) | 0.046 s (1.50×) | — | 0.057 s (1.87×) |
| crc64 | 0.031 s | 0.031 s (1.01×) | 0.037 s (1.20×) | — | 0.036 s (1.19×) |
| csv | 0.118 s | 0.081 s (0.68×) | 0.413 s (3.50×) | — | 0.230 s (1.94×) |
| dct | 0.140 s | 0.221 s (1.58×) | 0.469 s (3.35×) | — | 0.246 s (1.76×) |
| diff | 0.063 s | 0.109 s (1.72×) | 0.219 s (3.47×) | — | 0.097 s (1.54×) |
| dither | 0.180 s | 0.127 s (0.71×) | 0.453 s (2.52×) | — | 0.211 s (1.17×) |
| expr | 0.220 s | 0.147 s (0.66×) | 0.559 s (2.53×) | — | 0.257 s (1.17×) |
| fenwick | 0.094 s | 0.095 s (1.01×) | 0.113 s (1.20×) | — | 0.091 s (0.96×) |
| fft | 0.242 s | 0.238 s (0.98×) | 1.445 s (5.96×) | — | 0.952 s (3.93×) |
| fib | 0.126 s | 0.120 s (0.95×) | 0.125 s (0.99×) | 0.056 s (0.44×) | 0.058 s (0.46×) |
| fibmod | 0.341 s | 0.344 s (1.01×) | 0.299 s (0.88×) | — | 0.106 s (0.31×) |
| filters | 0.315 s | 0.306 s (0.97×) | 0.379 s (1.21×) | 0.161 s (0.51×) | 0.181 s (0.57×) |
| flood | 0.103 s | 0.133 s (1.29×) | 0.235 s (2.28×) | — | 0.242 s (2.34×) |
| floyd | 0.276 s | 0.174 s (0.63×) | 1.681 s (6.08×) | — | 1.339 s (4.84×) |
| fnv1a | 0.020 s | 0.020 s (1.03×) | 0.036 s (1.82×) | — | 0.046 s (2.34×) |
| gauss | 0.373 s | 0.363 s (0.97×) | 1.253 s (3.36×) | — | 0.910 s (2.44×) |
| hashmap | 0.109 s | 0.113 s (1.04×) | 0.133 s (1.22×) | — | 0.104 s (0.95×) |
| heap | 0.122 s | 0.135 s (1.10×) | 0.188 s (1.54×) | — | 0.202 s (1.65×) |
| heat | 0.236 s | 0.511 s (2.17×) | 2.519 s (10.69×) | — | 1.577 s (6.69×) |
| histeq | 0.088 s | 0.091 s (1.04×) | 0.311 s (3.55×) | — | 0.153 s (1.75×) |
| http | — | 1.152 s | 1.376 s | — | 0.887 s |
| http_echo | — | 1.640 s | 1.735 s | — | 1.248 s |
| http_parse | 0.229 s | 0.074 s (0.32×) | 0.434 s (1.89×) | — | 0.391 s (1.71×) |
| http_route | — | 1.490 s | 1.770 s | — | 1.249 s |
| huffman | 0.009 s | 0.010 s (1.11×) | 0.088 s (9.48×) | — | 0.082 s (8.75×) |
| hull | 0.467 s | 0.130 s (0.28×) | 0.153 s (0.33×) | — | 0.133 s (0.29×) |
| ini | 0.144 s | 0.141 s (0.98×) | 0.497 s (3.45×) | — | 0.278 s (1.93×) |
| integral | 0.448 s | 0.461 s (1.03×) | 0.681 s (1.52×) | — | 0.281 s (0.63×) |
| intervals | 0.361 s | 0.107 s (0.30×) | 0.077 s (0.21×) | — | 0.059 s (0.16×) |
| ising | 0.191 s | 0.194 s (1.02×) | 0.365 s (1.91×) | — | 0.200 s (1.05×) |
| json | 0.612 s | 0.361 s (0.59×) | 0.336 s (0.55×) | — | 0.303 s (0.50×) |
| kmeans | 0.758 s | 0.499 s (0.66×) | 0.935 s (1.23×) | — | 0.463 s (0.61×) |
| kmp | 0.105 s | 0.060 s (0.57×) | 0.321 s (3.04×) | — | 0.208 s (1.98×) |
| knapsack | 0.133 s | 0.133 s (1.00×) | 0.267 s (2.01×) | — | 0.274 s (2.06×) |
| knight | 0.455 s | 0.742 s (1.63×) | 0.973 s (2.14×) | — | 0.501 s (1.10×) |
| langton | 0.154 s | 0.150 s (0.97×) | 0.191 s (1.24×) | — | 0.191 s (1.24×) |
| lcs | 0.553 s | 0.467 s (0.84×) | 1.194 s (2.16×) | — | 1.022 s (1.85×) |
| levenshtein | 0.141 s | 0.079 s (0.56×) | 0.643 s (4.58×) | — | 0.535 s (3.81×) |
| life | 0.609 s | 0.868 s (1.43×) | 2.593 s (4.26×) | — | 1.159 s (1.90×) |
| lis | 0.245 s | 0.219 s (0.89×) | 0.241 s (0.98×) | — | 0.240 s (0.98×) |
| lisp | 0.197 s | 0.155 s (0.79×) | 0.552 s (2.81×) | — | 0.260 s (1.32×) |
| lru | 0.040 s | 0.041 s (1.02×) | 0.087 s (2.19×) | — | 0.088 s (2.22×) |
| lz77 | 0.008 s | 0.009 s (1.19×) | 4.272 s (551.74×) | — | 4.273 s (551.90×) |
| lzw | 0.058 s | 0.059 s (1.02×) | 0.101 s (1.75×) | — | 0.092 s (1.59×) |
| manacher | 0.045 s | 0.048 s (1.05×) | 0.056 s (1.24×) | — | 0.057 s (1.26×) |
| mandelbrot | 0.586 s | 0.663 s (1.13×) | 0.446 s (0.76×) | 0.188 s (0.32×) | 0.193 s (0.33×) |
| markdown | 0.201 s | 0.319 s (1.59×) | 1.459 s (7.26×) | — | 0.719 s (3.58×) |
| matchain | 0.035 s | 0.035 s (0.98×) | 0.079 s (2.24×) | — | 0.070 s (1.99×) |
| matmul | 0.158 s | 0.145 s (0.92×) | 0.082 s (0.52×) | 0.530 s (3.36×) | 0.053 s (0.34×) |
| maze | 0.022 s | 0.035 s (1.61×) | 0.038 s (1.75×) | — | 0.039 s (1.80×) |
| md5 | 0.031 s | 0.036 s (1.18×) | 0.048 s (1.56×) | — | 0.044 s (1.44×) |
| millerrabin | 0.591 s | 0.668 s (1.13×) | 1.032 s (1.75×) | — | 0.312 s (0.53×) |
| montecarlo | 0.578 s | 0.592 s (1.02×) | 0.583 s (1.01×) | — | 0.249 s (0.43×) |
| mst | 0.217 s | 0.071 s (0.33×) | 0.080 s (0.37×) | — | 0.100 s (0.46×) |
| murmur3 | 0.012 s | 0.012 s (1.04×) | 0.031 s (2.63×) | — | 0.042 s (3.49×) |
| nbody | 0.107 s | 0.117 s (1.10×) | 0.077 s (0.72×) | — | 0.077 s (0.72×) |
| nqueens | 1.160 s | 1.183 s (1.02×) | 1.278 s (1.10×) | — | 0.517 s (0.45×) |
| numparse | 0.274 s | 0.331 s (1.21×) | 0.707 s (2.58×) | — | 0.438 s (1.60×) |
| pagerank | 0.120 s | 0.059 s (0.49×) | 0.127 s (1.06×) | — | 0.104 s (0.87×) |
| partitions | 0.104 s | 0.093 s (0.90×) | 0.104 s (1.01×) | — | 0.104 s (1.01×) |
| paths | 0.062 s | 0.065 s (1.04×) | 0.108 s (1.74×) | 0.042 s (0.68×) | 0.109 s (1.75×) |
| pip | 0.390 s | 0.334 s (0.86×) | 0.595 s (1.52×) | — | 0.296 s (0.76×) |
| polyeval | 0.147 s | 0.147 s (1.00×) | 0.216 s (1.47×) | — | 0.097 s (0.66×) |
| prefix_sum | 0.209 s | 0.456 s (2.18×) | 0.210 s (1.00×) | 0.171 s (0.82×) | 0.166 s (0.79×) |
| qoi | 0.032 s | 0.043 s (1.36×) | 0.402 s (12.68×) | 0.033 s (1.04×) | 0.237 s (7.46×) |
| radix | 0.109 s | 0.112 s (1.03×) | 0.339 s (3.11×) | — | 0.356 s (3.26×) |
| randwalk | 0.237 s | 0.238 s (1.00×) | 0.424 s (1.79×) | — | 0.194 s (0.82×) |
| rangemin | 0.324 s | 0.489 s (1.51×) | 0.693 s (2.14×) | — | 0.527 s (1.62×) |
| records | 0.024 s | 0.088 s (3.75×) | 0.093 s (3.94×) | 0.059 s (2.50×) | 0.062 s (2.63×) |
| regex | 0.059 s | 0.071 s (1.20×) | 0.137 s (2.31×) | — | 0.077 s (1.30×) |
| rle | 0.027 s | 0.032 s (1.17×) | 0.395 s (14.50×) | — | 0.249 s (9.12×) |
| roman | 0.071 s | 0.205 s (2.88×) | 0.548 s (7.69×) | — | 0.265 s (3.72×) |
| rotate | 0.272 s | 0.364 s (1.34×) | 0.787 s (2.90×) | — | 0.432 s (1.59×) |
| rule110 | 0.368 s | 0.522 s (1.42×) | 1.899 s (5.16×) | — | 1.065 s (2.89×) |
| sandpile | 0.324 s | 0.832 s (2.57×) | 0.756 s (2.33×) | — | 0.755 s (2.33×) |
| scale | 0.434 s | 0.512 s (1.18×) | 0.756 s (1.74×) | 0.354 s (0.82×) | 0.343 s (0.79×) |
| segments | 0.169 s | 0.162 s (0.96×) | 0.149 s (0.88×) | — | 0.080 s (0.47×) |
| select | 0.757 s | 0.945 s (1.25×) | 1.657 s (2.19×) | — | 0.907 s (1.20×) |
| semver | 0.410 s | 0.418 s (1.02×) | 1.150 s (2.81×) | — | 0.602 s (1.47×) |
| sha1 | 0.018 s | 0.020 s (1.11×) | 0.068 s (3.86×) | — | 0.067 s (3.82×) |
| sha256 | 0.015 s | 0.017 s (1.08×) | 0.138 s (9.01×) | — | 0.140 s (9.16×) |
| shuffle | 0.152 s | 0.139 s (0.92×) | 0.288 s (1.90×) | — | 0.315 s (2.08×) |
| sieve | 0.169 s | 0.238 s (1.41×) | 0.891 s (5.27×) | — | 0.447 s (2.64×) |
| siphash | 0.044 s | 0.043 s (0.98×) | 0.128 s (2.90×) | — | 0.071 s (1.60×) |
| sort | 1.806 s | 0.219 s (0.12×) | 0.151 s (0.08×) | 0.138 s (0.08×) | 0.121 s (0.07×) |
| soundex | 0.249 s | 0.309 s (1.24×) | 1.513 s (6.08×) | — | 0.683 s (2.75×) |
| sudoku | 0.251 s | 0.302 s (1.21×) | 0.877 s (3.50×) | — | 0.592 s (2.36×) |
| sum_of_squares | 0.037 s | 0.065 s (1.77×) | 0.043 s (1.16×) | 0.083 s (2.24×) | 0.027 s (0.74×) |
| template | 0.131 s | 0.260 s (1.99×) | 0.661 s (5.06×) | — | 0.355 s (2.71×) |
| tokenize | 0.091 s | 0.047 s (0.52×) | 0.453 s (4.99×) | — | 0.217 s (2.39×) |
| topo | 0.034 s | 0.058 s (1.72×) | 0.120 s (3.56×) | — | 0.103 s (3.06×) |
| totient | 0.180 s | 0.181 s (1.01×) | 0.257 s (1.43×) | — | 0.275 s (1.53×) |
| traffic | 0.453 s | 0.925 s (2.04×) | 1.476 s (3.26×) | — | 0.861 s (1.90×) |
| tree | 1.117 s | 1.272 s (1.14×) | 0.362 s (0.32×) | 0.768 s (0.69×) | 0.196 s (0.18×) |
| trie | 0.034 s | 0.060 s (1.77×) | 0.313 s (9.23×) | — | 0.303 s (8.95×) |
| tsp | 0.211 s | 0.292 s (1.39×) | 0.887 s (4.20×) | — | 0.653 s (3.10×) |
| ui | — | — | 0.119 s | — | 0.089 s |
| url | 0.252 s | 0.131 s (0.52×) | 1.174 s (4.65×) | — | 0.547 s (2.17×) |
| utf8 | 0.064 s | 0.076 s (1.19×) | 0.241 s (3.78×) | — | 0.098 s (1.53×) |
| varint | 0.053 s | 0.073 s (1.37×) | 0.172 s (3.23×) | — | 0.167 s (3.14×) |
| vm | 0.022 s | 0.030 s (1.37×) | 1.078 s (49.79×) | — | 1.078 s (49.80×) |
| wordfreq | 0.125 s | 0.060 s (0.48×) | 0.624 s (5.00×) | — | 0.373 s (2.99×) |
| wordwrap | 0.065 s | 0.236 s (3.65×) | 0.366 s (5.67×) | — | 0.250 s (3.87×) |
| xmltags | 0.096 s | 0.064 s (0.67×) | 0.480 s (5.00×) | — | 0.292 s (3.05×) |
| xxhash32 | 0.010 s | 0.011 s (1.08×) | 0.031 s (3.02×) | — | 0.040 s (3.96×) |
| xxhash64 | 0.010 s | 0.010 s (0.96×) | 0.019 s (1.80×) | — | 0.018 s (1.70×) |
| zalgo | 0.027 s | 0.033 s (1.21×) | 0.052 s (1.88×) | — | 0.051 s (1.87×) |

### filters, qoi and paths on CI machines (2026-11-17)

The bench workflow (run 43975091821, commit 6024f9c). Ratios to C; Rust + Rayon and Mimic, all cores, are the parallel columns.

| | C | Rust | Mimic, 1 core | Rust + Rayon, all cores | Mimic, all cores |
|---|---|---|---|---|---|
| filters, macOS | 0.198 s | 0.97× | 1.35× | 0.59× | 0.46× |
| filters, Linux | 0.215 s | 0.90× | 1.30× | 0.67× | 0.61× |
| filters, Windows | 0.126 s | 0.77× | 1.78× | 0.74× | 0.81× |
| paths, macOS | 0.053 s | 0.93× | 2.48× | 0.57× | 2.28× |
| paths, Linux | 0.064 s | 1.06× | 2.70× | 0.66× | 2.70× |
| paths, Windows | 0.044 s | 1.02× | 1.94× | 0.60× | 1.95× |
| qoi, macOS | 0.052 s | 0.64× | 11.01× | 0.77× | 5.77× |
| qoi, Linux | 0.025 s | 1.24× | 14.65× | 0.91× | 8.70× |
| qoi, Windows | 0.016 s | 1.38× | 14.29× | 1.00× | 8.42× |

`filters` is ahead of Rayon on all cores on macOS and Linux. `paths` (a binary heap in a record stepped by `settle`) is 2–2.7× C: each step goes through the record and the heap's lists, where C writes into arrays; the two searches run one after the other (Rayon runs them at once). `qoi` is the largest gap left: each pixel builds a few small lists (a run byte, the pixel's bytes) before they join the output, which C writes byte by byte.

### On CI machines, with Rust + Rayon (byte and pixel round, 2026-11-17)

The bench workflow (run 43929837181, commit 3da7f96), after the round prompted by the new `scale` benchmark and the transcoding example: byte data read and written directly, heavy loop elements shared over the cores, element functions inlined into fused loops, a plain divide for operands that are not negative, tuples of numbers in registers. Ratios to C; Rust + Rayon and Mimic, all cores, are the parallel columns.

**macOS (arm64)**

| Benchmark | C | Rust | Mimic, 1 core | Rust + Rayon, all cores | Mimic, all cores |
|---|---|---|---|---|---|
| fib | 0.133 s | 0.155 s (1.16×) | 0.137 s (1.03×) | 0.049 s (0.37×) | 0.048 s (0.36×) |
| http | 0.303 s | 0.371 s (1.22×) | 0.559 s (1.84×) | — | 0.451 s (1.49×) |
| json | 0.333 s | 0.209 s (0.63×) | 0.287 s (0.86×) | — | 0.264 s (0.79×) |
| mandelbrot | 0.847 s | 0.806 s (0.95×) | 0.508 s (0.60×) | 0.272 s (0.32×) | 0.187 s (0.22×) |
| matmul | 0.255 s | 0.273 s (1.07×) | 0.039 s (0.15×) | 0.306 s (1.20×) | 0.037 s (0.15×) |
| nbody | 0.043 s | 0.058 s (1.34×) | 0.052 s (1.19×) | — | 0.047 s (1.07×) |
| prefix_sum | 0.159 s | 0.277 s (1.74×) | 0.131 s (0.83×) | 0.106 s (0.67×) | 0.078 s (0.49×) |
| records | 0.014 s | 0.039 s (2.82×) | 0.036 s (2.56×) | 0.037 s (2.68×) | 0.023 s (1.63×) |
| scale | 0.171 s | 0.292 s (1.70×) | 0.546 s (3.19×) | 0.172 s (1.01×) | 0.154 s (0.90×) |
| sort | 1.210 s | 0.259 s (0.21×) | 0.161 s (0.13×) | 0.154 s (0.13×) | 0.112 s (0.09×) |
| sum_of_squares | 0.039 s | 0.049 s (1.26×) | 0.032 s (0.82×) | 0.029 s (0.76×) | 0.013 s (0.33×) |
| tree | 0.345 s | 0.441 s (1.28×) | 0.266 s (0.77×) | 0.321 s (0.93×) | 0.243 s (0.70×) |

**Linux (x86-64)**

| Benchmark | C | Rust | Mimic, 1 core | Rust + Rayon, all cores | Mimic, all cores |
|---|---|---|---|---|---|
| fib | 0.113 s | 0.121 s (1.07×) | 0.101 s (0.89×) | 0.048 s (0.43×) | 0.047 s (0.41×) |
| http | 0.298 s | 0.687 s (2.31×) | 0.513 s (1.72×) | — | 0.454 s (1.52×) |
| json | 0.328 s | 0.263 s (0.80×) | 0.313 s (0.96×) | — | 0.291 s (0.89×) |
| mandelbrot | 0.577 s | 0.655 s (1.13×) | 0.446 s (0.77×) | 0.181 s (0.31×) | 0.184 s (0.32×) |
| matmul | 0.201 s | 0.198 s (0.99×) | 0.077 s (0.38×) | 0.409 s (2.04×) | 0.044 s (0.22×) |
| nbody | 0.100 s | 0.111 s (1.11×) | 0.066 s (0.66×) | — | 0.066 s (0.66×) |
| prefix_sum | 0.439 s | 0.488 s (1.11×) | 0.443 s (1.01×) | 0.259 s (0.59×) | 0.247 s (0.56×) |
| records | 0.027 s | 0.083 s (3.09×) | 0.084 s (3.15×) | 0.054 s (2.02×) | 0.049 s (1.85×) |
| scale | 0.212 s | 0.492 s (2.33×) | 0.744 s (3.52×) | 0.349 s (1.65×) | 0.334 s (1.58×) |
| sort | 0.900 s | 0.231 s (0.26×) | 0.212 s (0.24×) | 0.142 s (0.16×) | 0.133 s (0.15×) |
| sum_of_squares | 0.031 s | 0.058 s (1.86×) | 0.031 s (1.01×) | 0.075 s (2.42×) | 0.016 s (0.51×) |
| tree | 0.528 s | 0.618 s (1.17×) | 0.342 s (0.65×) | 0.446 s (0.84×) | 0.170 s (0.32×) |

**Windows (x86-64)** (no C version of the server: http has no ratio)

| Benchmark | C | Rust | Mimic, 1 core | Rust + Rayon, all cores | Mimic, all cores |
|---|---|---|---|---|---|
| fib | 0.129 s | 0.112 s (0.87×) | 0.114 s (0.88×) | 0.053 s (0.41×) | 0.058 s (0.45×) |
| http | — | 0.749 s | 0.587 s | — | 0.667 s |
| json | 0.571 s | 0.338 s (0.59×) | 0.389 s (0.68×) | — | 0.345 s (0.60×) |
| mandelbrot | 0.646 s | 0.684 s (1.06×) | 0.220 s (0.34×) | 0.202 s (0.31×) | 0.082 s (0.13×) |
| matmul | 0.306 s | 0.300 s (0.98×) | 0.105 s (0.34×) | 0.507 s (1.66×) | 0.064 s (0.21×) |
| nbody | 0.092 s | 0.101 s (1.09×) | 0.076 s (0.82×) | — | 0.076 s (0.82×) |
| prefix_sum | 0.326 s | 0.743 s (2.28×) | 0.337 s (1.03×) | 0.191 s (0.59×) | 0.204 s (0.63×) |
| records | 0.033 s | 0.099 s (3.03×) | 0.114 s (3.49×) | 0.061 s (1.85×) | 0.076 s (2.33×) |
| scale | 0.506 s | 0.580 s (1.14×) | 0.760 s (1.50×) | 0.372 s (0.74×) | 0.391 s (0.77×) |
| sort | 1.874 s | 0.256 s (0.14×) | 0.505 s (0.27×) | 0.157 s (0.08×) | 0.279 s (0.15×) |
| sum_of_squares | 0.039 s | 0.071 s (1.83×) | 0.045 s (1.16×) | 0.048 s (1.24×) | 0.028 s (0.73×) |
| tree | 1.214 s | 1.369 s (1.13×) | 0.429 s (0.35×) | 0.817 s (0.67×) | 0.214 s (0.18×) |

Where Mimic is behind C: `scale` on one core (1.5× on Windows to 3.5× on Linux; C knows the four sizes at compile time and turns every division into a multiplication, and Mimic checks bounds and rounds `div` downwards; on all cores Mimic is ahead of Rayon on macOS and Windows), `records` (one heap block per record: 1.6× to 2.3× C on all cores), and `http` on one core (1.7× to 1.8×). The machines change from run to run (an AMD EPYC 7763, 9V45 or 9V74 for Linux and Windows), and so do C's times: compare within a table.

### On CI machines, with Rust + Rayon (after the speed round, 2026-11-16)

The bench workflow (run 43823317121, commit 33f5e2d) on GitHub's shared runners: compare the ratios, not the times, and expect a few percent of noise between runs. The ratio is to C; Rust + Rayon and Mimic, all cores, are the parallel columns.

**macOS arm64** (3 cores)

| Benchmark | C | Rust | Mimic, 1 core | Rust + Rayon, all cores | Mimic, all cores |
|---|---|---|---|---|---|
| fib | 0.124 s | 0.132 s (1.07×) | 0.132 s (1.07×) | 0.049 s (0.40×) | 0.046 s (0.37×) |
| http | 0.157 s | 0.285 s (1.81×) | 0.396 s (2.52×) | — | 0.385 s (2.45×) |
| json | 0.239 s | 0.143 s (0.60×) | 0.222 s (0.93×) | — | 0.184 s (0.77×) |
| mandelbrot | 0.678 s | 0.709 s (1.04×) | 0.462 s (0.68×) | 0.252 s (0.37×) | 0.160 s (0.24×) |
| matmul | 0.206 s | 0.212 s (1.03×) | 0.032 s (0.15×) | 0.274 s (1.33×) | 0.030 s (0.15×) |
| nbody | 0.040 s | 0.052 s (1.28×) | 0.045 s (1.12×) | — | 0.041 s (1.02×) |
| prefix_sum | 0.113 s | 0.237 s (2.09×) | 0.130 s (1.15×) | 0.085 s (0.75×) | 0.073 s (0.64×) |
| records | 0.013 s | 0.036 s (2.84×) | 0.025 s (1.96×) | 0.027 s (2.12×) | 0.020 s (1.55×) |
| sort | 1.044 s | 0.161 s (0.15×) | 0.120 s (0.11×) | 0.151 s (0.14×) | 0.078 s (0.07×) |
| sum_of_squares | 0.028 s | 0.042 s (1.51×) | 0.028 s (1.00×) | 0.028 s (1.00×) | 0.014 s (0.50×) |
| tree | 0.320 s | 0.355 s (1.11×) | 0.204 s (0.64×) | 0.200 s (0.63×) | 0.103 s (0.32×) |
| ui | — | — | 0.085 s | — | 0.044 s |

**Linux x86_64** (AMD EPYC, 4 logical CPUs: 2 cores × 2 threads)

| Benchmark | C | Rust | Mimic, 1 core | Rust + Rayon, all cores | Mimic, all cores |
|---|---|---|---|---|---|
| fib | 0.076 s | 0.077 s (1.00×) | 0.077 s (1.01×) | 0.031 s (0.40×) | 0.032 s (0.42×) |
| http | 0.188 s | 0.310 s (1.65×) | 0.260 s (1.38×) | — | 0.246 s (1.30×) |
| json | 0.177 s | 0.157 s (0.89×) | 0.175 s (0.99×) | — | 0.165 s (0.93×) |
| mandelbrot | 0.411 s | 0.422 s (1.03×) | 0.141 s (0.34×) | 0.124 s (0.30×) | 0.043 s (0.11×) |
| matmul | 0.099 s | 0.097 s (0.98×) | 0.052 s (0.53×) | 0.247 s (2.49×) | 0.030 s (0.30×) |
| nbody | 0.062 s | 0.071 s (1.14×) | 0.036 s (0.58×) | — | 0.036 s (0.58×) |
| prefix_sum | 0.320 s | 0.352 s (1.10×) | 0.313 s (0.98×) | 0.181 s (0.57×) | 0.165 s (0.52×) |
| records | 0.019 s | 0.075 s (4.02×) | 0.060 s (3.22×) | 0.047 s (2.53×) | 0.035 s (1.89×) |
| sort | 0.421 s | 0.145 s (0.34×) | 0.147 s (0.35×) | 0.095 s (0.22×) | 0.106 s (0.25×) |
| sum_of_squares | 0.009 s | 0.016 s (1.83×) | 0.009 s (0.99×) | 0.009 s (1.04×) | 0.005 s (0.55×) |
| tree | 0.305 s | 0.404 s (1.32×) | 0.227 s (0.74×) | 0.337 s (1.11×) | 0.155 s (0.51×) |
| ui | — | — | 0.072 s | — | 0.048 s |

**Windows x86_64** (4 logical CPUs)

| Benchmark | C | Rust | Mimic, 1 core | Rust + Rayon, all cores | Mimic, all cores |
|---|---|---|---|---|---|
| fib | 0.140 s | 0.123 s (0.88—) | 0.128 s (0.91—) | 0.054 s (0.39—) | 0.058 s (0.41—) |
| http | — | 0.731 s | 0.616 s | — | 0.652 s |
| json | 0.594 s | 0.375 s (0.63—) | 0.330 s (0.56—) | — | 0.296 s (0.50—) |
| mandelbrot | 0.640 s | 0.743 s (1.16—) | 0.418 s (0.65—) | 0.204 s (0.32—) | 0.182 s (0.29—) |
| matmul | 0.137 s | 0.148 s (1.08—) | 0.093 s (0.68—) | 0.456 s (3.34—) | 0.055 s (0.41—) |
| nbody | 0.119 s | 0.127 s (1.06—) | 0.078 s (0.66—) | — | 0.081 s (0.68—) |
| prefix_sum | 0.228 s | 0.483 s (2.12—) | 0.231 s (1.01—) | 0.173 s (0.76—) | 0.184 s (0.81—) |
| records | 0.021 s | 0.087 s (4.18—) | 0.101 s (4.88—) | 0.058 s (2.83—) | 0.069 s (3.36—) |
| sort | 1.684 s | 0.233 s (0.14—) | 0.155 s (0.09—) | 0.145 s (0.09—) | 0.124 s (0.07—) |
| sum_of_squares | 0.036 s | 0.071 s (1.94—) | 0.042 s (1.15—) | 0.092 s (2.54—) | 0.025 s (0.69—) |
| tree | 1.129 s | 1.291 s (1.14—) | 0.345 s (0.31—) | 0.786 s (0.70—) | 0.192 s (0.17—) |
| ui | — | — | 0.130 s | — | 0.088 s |

Since v0.3.13 (the section below): the HTTP server waits on no lock (Linux 1.71× → 1.30× C); prefix sums give each thread one contiguous run of chunks; parallel `fib` runs as fork-join with plain sequential leaves (Linux 0.55× → 0.42× C, Windows 0.61× → 0.41×). Mimic, all cores, against Rayon: ahead or even on every benchmark on macOS; on Linux ahead or even on all but sort (0.106 s against 0.095 s); on Windows ahead on mandelbrot, matmul, sort, sum of squares and tree, and behind on fib (0.058 / 0.054 s), prefix sum (0.184 / 0.173 s) and records (0.069 / 0.058 s, and 4.9× C on one core).

### On CI machines, with Rust + Rayon (v0.3.13, 2026-11-16)

The bench workflow on GitHub's shared runners (3 or 4 cores, other jobs beside them: compare the ratios, not the times). The ratio is to C; Rust + Rayon and Mimic, all cores, are the parallel columns.

**macOS arm64**: Apple M1 (Virtual), Darwin 24.6.0, 3 cores, load average 14.9 at the end.

| Benchmark | C | Rust | Mimic, 1 core | Rust + Rayon, all cores | Mimic, all cores |
|---|---|---|---|---|---|
| fib | 0.140 s | 0.159 s (1.13×) | 0.138 s (0.99×) | 0.065 s (0.46×) | 0.063 s (0.45×) |
| http | 0.286 s | 0.445 s (1.55×) | 0.561 s (1.96×) | — | 0.554 s (1.94×) |
| json | 0.297 s | 0.162 s (0.54×) | 0.276 s (0.93×) | — | 0.224 s (0.76×) |
| mandelbrot | 0.790 s | 0.833 s (1.05×) | 0.568 s (0.72×) | 0.321 s (0.41×) | 0.199 s (0.25×) |
| matmul | 0.286 s | 0.288 s (1.00×) | 0.050 s (0.17×) | 0.410 s (1.43×) | 0.048 s (0.17×) |
| nbody | 0.049 s | 0.059 s (1.22×) | 0.049 s (1.00×) | — | 0.056 s (1.14×) |
| prefix_sum | 0.188 s | 0.311 s (1.65×) | 0.156 s (0.83×) | 0.123 s (0.65×) | 0.106 s (0.57×) |
| records | 0.015 s | 0.047 s (3.10×) | 0.034 s (2.23×) | 0.043 s (2.78×) | 0.023 s (1.53×) |
| sort | 1.246 s | 0.209 s (0.17×) | 0.166 s (0.13×) | 0.181 s (0.15×) | 0.102 s (0.08×) |
| sum_of_squares | 0.031 s | 0.045 s (1.48×) | 0.032 s (1.05×) | 0.038 s (1.24×) | 0.018 s (0.60×) |
| tree | 0.413 s | 0.511 s (1.24×) | 0.258 s (0.62×) | 0.350 s (0.85×) | 0.106 s (0.26×) |
| ui | — | — | 0.119 s | — | 0.114 s |

**Linux x86_64**: AMD EPYC 7763 64-Core Processor, Linux 7.0.0-1017-azure, 4 cores, load average 1.7 at the end.

| Benchmark | C | Rust | Mimic, 1 core | Rust + Rayon, all cores | Mimic, all cores |
|---|---|---|---|---|---|
| fib | 0.113 s | 0.121 s (1.07×) | 0.131 s (1.16×) | 0.048 s (0.43×) | 0.062 s (0.55×) |
| http | 0.302 s | 0.732 s (2.43×) | 0.585 s (1.94×) | — | 0.515 s (1.71×) |
| json | 0.336 s | 0.273 s (0.81×) | 0.318 s (0.95×) | — | 0.291 s (0.86×) |
| mandelbrot | 0.578 s | 0.655 s (1.13×) | 0.446 s (0.77×) | 0.180 s (0.31×) | 0.184 s (0.32×) |
| matmul | 0.203 s | 0.203 s (1.00×) | 0.078 s (0.39×) | 0.411 s (2.02×) | 0.045 s (0.22×) |
| nbody | 0.100 s | 0.111 s (1.11×) | 0.065 s (0.65×) | — | 0.065 s (0.65×) |
| prefix_sum | 0.456 s | 0.505 s (1.11×) | 0.457 s (1.00×) | 0.262 s (0.57×) | 0.253 s (0.56×) |
| records | 0.029 s | 0.087 s (3.00×) | 0.085 s (2.93×) | 0.054 s (1.87×) | 0.051 s (1.74×) |
| sort | 0.907 s | 0.236 s (0.26×) | 0.224 s (0.25×) | 0.142 s (0.16×) | 0.142 s (0.16×) |
| sum_of_squares | 0.031 s | 0.058 s (1.86×) | 0.032 s (1.01×) | 0.076 s (2.42×) | 0.016 s (0.51×) |
| tree | 0.528 s | 0.633 s (1.20×) | 0.346 s (0.66×) | 0.491 s (0.93×) | 0.175 s (0.33×) |
| ui | — | — | 0.105 s | — | 0.069 s |

**Windows x86_64**: Intel64 Family 6 Model 207 Stepping 2, GenuineIntel, Windows 2025Server, 4 cores, load average 0.0 at the end.

| Benchmark | C | Rust | Mimic, 1 core | Rust + Rayon, all cores | Mimic, all cores |
|---|---|---|---|---|---|
| fib | 0.109 s | 0.094 s (0.86×) | 0.135 s (1.24×) | 0.043 s (0.40×) | 0.066 s (0.61×) |
| http | — | 0.550 s | 0.477 s | — | 0.554 s |
| json | 0.480 s | 0.285 s (0.59×) | 0.329 s (0.69×) | — | 0.301 s (0.63×) |
| mandelbrot | 0.541 s | 0.573 s (1.06×) | 0.183 s (0.34×) | 0.168 s (0.31×) | 0.068 s (0.13×) |
| matmul | 0.264 s | 0.269 s (1.02×) | 0.083 s (0.31×) | 0.421 s (1.59×) | 0.053 s (0.20×) |
| nbody | 0.076 s | 0.083 s (1.09×) | 0.062 s (0.82×) | — | 0.062 s (0.81×) |
| prefix_sum | 0.288 s | 0.669 s (2.32×) | 0.300 s (1.04×) | 0.161 s (0.56×) | 0.182 s (0.63×) |
| records | 0.025 s | 0.084 s (3.32×) | 0.096 s (3.79×) | 0.050 s (1.98×) | 0.065 s (2.56×) |
| sort | 1.616 s | 0.220 s (0.14×) | 0.414 s (0.26×) | 0.136 s (0.08×) | 0.243 s (0.15×) |
| sum_of_squares | 0.032 s | 0.060 s (1.86×) | 0.037 s (1.14×) | 0.040 s (1.25×) | 0.023 s (0.72×) |
| tree | 1.049 s | 1.180 s (1.12×) | 0.372 s (0.35×) | 0.682 s (0.65×) | 0.186 s (0.18×) |
| ui | — | — | 0.125 s | — | 0.084 s |

Mimic is ahead of Rayon on all eight benchmarks on macOS, on five of eight on Linux (fib behind, mandelbrot and sort even), and on four on Windows, where fib, prefix sum, records and sort are behind, and records on one core is 3.8× C (2.2–2.9× elsewhere). The HTTP server is 1.7–1.9× C everywhere: under load about 30% of its busy time waits on the event loop's lock ([gaps.md](docs/gaps.md)).

### Against Rust + Rayon (2026-11-16)

Apple M3 Pro, 12 cores, macOS, load average 11–15 (other work running). Best of 5 runs; the ratio is to C. Rust + Rayon and Mimic, all cores, are the two parallel columns; nbody (five bodies, one step after another) has no Rayon version.

| Benchmark | C | Rust | Mimic, 1 core | Rust + Rayon, all cores | Mimic, all cores |
|---|---|---|---|---|---|
| fib(38) | 0.512 s | 1.11× | 1.02× | **0.16×** | 0.20× |
| mandelbrot | 2.406 s | 1.15× | 0.73× | 0.15× | **0.11×** |
| matmul 1024² | 0.778 s | 1.00× | 0.12× | 0.60× | **0.11×** |
| nbody, 1M steps | 0.173 s | 1.26× | 1.00× | — | 1.00× |
| prefix sum, 100M | 0.420 s | 2.44× | 0.97× | **0.37×** | 0.63× |
| records | 0.041 s | 3.30× | 2.46× | 2.13× | **1.14×** |
| sort 10M integers | 4.371 s | 0.15× | 0.09× | 0.06× | 0.06× |
| sum of squares, 100M | 0.120 s | 1.63× | 1.00× | 0.49× | **0.24×** |
| tree | 1.395 s | 1.14× | 0.57× | 0.52× | **0.13×** |

Mimic with no annotations is faster than hand-written Rayon on six of the eight, and ties on sort. Rayon wins two:
* **prefix sum (0.37× against 0.63×).** The Rayon version writes the running sums in place into one buffer, in chunks of a million; Mimic's two-pass scan makes the first pass's sums and then a second array.
* **fib (0.16× against 0.20×).** `rayon::join` steals work with less overhead per split than Mimic's fork-join, which also guards each native call's depth.

Matmul with Rayon is the plain loop split by rows (0.60×); Mimic's kernel is blocked and SIMD (0.11×) on one core already.

### Linux and Windows in CI (2026-11-14)

The bench workflow on GitHub's 4-core runners, commit 240d7d8, best of 5
runs; the ratio is to C (below 1.0 is faster than C). The two runners have
different CPUs, so compare each row with its own C, not across systems.

**Linux x86_64** (AMD EPYC 9V74, Zen 4 with AVX-512):

| Benchmark | C | Rust | Mimic, 1 core | Mimic, all cores |
|---|---|---|---|---|
| fib | 0.091 s | 1.15× | 1.24× | **0.58×** |
| http | 0.224 s | 2.24× | 1.77× | 1.60× |
| json | 0.240 s | 0.89× | 1.04× | **0.95×** |
| mandelbrot | 0.490 s | 1.16× | **0.31×** | **0.12×** |
| matmul | 0.160 s | 1.00× | **0.39×** | **0.23×** |
| nbody | 0.088 s | 1.06× | **0.60×** | **0.60×** |
| prefix_sum | 0.364 s | 1.08× | 1.00× | **0.61×** |
| records | 0.021 s | 4.32× | 3.95× | 2.14× |
| sort | 0.705 s | 0.27× | **0.25×** | **0.16×** |
| sum_of_squares | 0.014 s | 2.66× | 1.01× | **0.56×** |
| tree | 0.468 s | 1.36× | **0.63×** | **0.45×** |
| ui | — | — | 0.084 s | 0.056 s |

**Windows x86_64** (AMD Zen 3, AVX2, no AVX-512; Windows Server 2025):

| Benchmark | C | Rust | Mimic, 1 core | Mimic, all cores |
|---|---|---|---|---|
| fib | 0.127 s | 0.94× | 1.18× | 1.37× |
| http | — | 0.962 s | 0.761 s | 0.819 s |
| json | 0.593 s | 0.59× | **0.56×** | **0.50×** |
| mandelbrot | 0.585 s | 1.13× | 1.07× | **0.50×** |
| matmul | 0.160 s | 0.88× | **0.51×** | **0.33×** |
| nbody | 0.106 s | 1.10× | **0.86×** | **0.86×** |
| prefix_sum | 0.188 s | 2.21× | 1.05× | 1.42× |
| records | 0.022 s | 3.91× | 3.72× | 2.37× |
| sort | 1.803 s | 0.12× | **0.08×** | **0.06×** |
| sum_of_squares | 0.035 s | 1.79× | 2.52× | 1.36× |
| tree | 1.064 s | 1.13× | **0.33×** | **0.22×** |
| ui | — | — | 0.124 s | 0.082 s |

http has no C row on Windows (the C server is POSIX-only); the times are
the server's for 400,000 requests.

Windows was behind Linux in four places; the speed probe
(`tools/speed-probe.py`, a manual workflow) found why, and all four are
fixed (2026-11-15):
* **Windows code was built for the 2003 x86-64 baseline** (no AVX2, no
  FMA): the MinGW host triple took Clang's cross-compiling defaults. That
  was mandelbrot without SIMD and sum_of_squares at 2.5× C.
* **Idle workers spun** (`Sleep(0)` returns at once), taking the cores the
  working threads needed: fib on all cores slower than on one.
* **The parallel scan's small chunks** cost more than they gave on Windows:
  prefix_sum on 4 threads slower than on one.

**Windows x86_64 after the fixes** (commit ea6c780; this run's runner had an
AMD Zen 5, so compare ratios, not times, with the table above):

| Benchmark | C | Rust | Mimic, 1 core | Mimic, all cores |
|---|---|---|---|---|
| fib | 0.080 s | 1.09× | 1.35× | **0.67×** |
| http | — | 0.442 s | 0.341 s | 0.318 s |
| json | 0.419 s | 0.67× | **0.52×** | **0.47×** |
| mandelbrot | 0.437 s | 0.99× | **0.33×** | **0.13×** |
| matmul | 0.090 s | 1.06× | **0.69×** | **0.42×** |
| nbody | 0.069 s | 1.13× | **0.70×** | **0.70×** |
| prefix_sum | 0.183 s | 2.09× | 1.05× | **0.79×** |
| records | 0.021 s | 3.95× | 3.47× | 2.53× |
| sort | 1.225 s | 0.14× | **0.10×** | **0.09×** |
| sum_of_squares | 0.014 s | 1.59× | 1.32× | 1.09× |
| tree | 0.866 s | 1.15× | **0.28×** | **0.21×** |
| ui | — | — | 0.106 s | 0.068 s |

### All benchmarks (after F, 2026-11-13 evening)

Apple M3 Pro, 12 cores, `bench/run.py`, load average 5 to 7 from other
programs; the ratio is to C.

| Benchmark | C | Rust | Mimic, 1 core | Mimic, all cores |
|---|---|---|---|---|
| fib | 0.537 s | 1.07× | 1.01× | **0.15×** |
| json | 1.048 s | 0.59× | **0.85×** | **0.68×** |
| mandelbrot | 2.727 s | 1.16× | **0.71×** | **0.10×** |
| nbody | 0.174 s | 1.26× | 1.00× | 1.00× |
| prefix_sum | 0.429 s | 2.44× | **0.97×** | **0.66×** |
| records | 0.042 s | 3.40× | 2.24× | **1.00×** |
| sum_of_squares | 0.124 s | 1.70× | 1.00× | **0.24×** |
| tree | 1.444 s | 1.16× | **0.57×** | **0.12×** |

mandelbrot's one-core time is with SIMD across elements (8 points at once,
see design.md); C and Rust do one point at a time.

All of these are f64 or i64 programs, so the GPU takes no part (Apple
GPUs have no f64). An f32 Mandelbrot of 4M points: 0.30 s on all CPU
cores, 0.15 s with the GPU (kernel 18 ms).

### All benchmarks (after F3)

Apple M3 Pro, 12 cores, 2026-11-13, best of 5 runs; the ratio is to C.
Other programs kept the load average near 10, so all-core times are on the
slow side.

| Benchmark | C | Rust | Mimic, 1 core | Mimic, all cores |
|---|---|---|---|---|
| fib | 0.567 s | 1.08× | 1.03× | **0.19×** |
| http | 0.706 s | 2.16× | 1.88× | 1.27× |
| json | 1.134 s | 0.60× | **0.97×** | **0.75×** |
| mandelbrot | 2.639 s | 1.16× | 1.10× | **0.13×** |
| matmul | 0.895 s | 1.01× | **0.09×** | **0.08×** |
| nbody | 0.192 s | 1.31× | 1.03× | 1.04× |
| prefix_sum | 0.475 s | 2.32× | **0.99×** | **0.63×** |
| records | 0.044 s | 3.41× | 7.43× | 3.50× |
| sort | 4.894 s | 0.15× | **0.07×** | **0.03×** |
| sum_of_squares | 0.134 s | 1.60× | 1.01× | **0.23×** |
| tree | 1.566 s | 1.15× | **0.60×** | **0.14×** |

(http's C is a floor that never parses requests; json's C a hand-written
parser for one record shape. records measured 5.9× on its own run.)

### records: reuse in place (27× → 5.9× C)

A million records `{id, name, x, v}` (a string and numbers), updated five
times with `{ p with x: …, v: … }` over the whole list, then summed. C and
Rust update their arrays in place; Mimic's values are immutable,
so in principle each step builds a new list of new records. Apple M3 Pro,
2026-11-13.

| Benchmark | C | Rust | Mimic, 1 core | Mimic, all cores |
|---|---|---|---|---|
| records | 0.046 s | 3.33× | **5.89×** | **2.53×** |

| Step | 1 core | All cores |
|---|---|---|
| before | 1.94 s CPU (about 40× C) | — |
| numbers stored raw in records; `with` inline; `¨` lends and moves | 1.208 s (26.7×) | 0.542 s (12.0×) |
| reuse in place (consumed parameters, moving locals, `¨` hands elements over) | 0.538 s (11.9×) | 0.276 s (6.1×) |
| `¨` over numbers without boxing them | 0.407 s (9.0×) | 0.212 s (4.7×) |
| `¨` over a list of records fused into the loop around it | 0.270 s (5.9×) | 0.116 s (2.5×) |
| `with` checks for the only reference inline | 0.189 s (4.6×) | 0.087 s (2.1×) |
| chains `xs ¨ f ¨ g ¨ …` fused: each record through every step while it is at hand | 0.185 s (3.9×) | 0.077 s (1.6×) |
| `xs ¨ f` making records fused (no `⍳` list, no boxed call, in parallel); nothing freed one by one at exit; a moved-out local costs no release call | **0.094 s (2.2×)** | **0.042 s (1.0×)** |

* **Raw number fields:** numbers in records and variants are stored in
  the object itself (8 bytes), not as a boxed value per field (the
  program's own types on 64-bit targets; generic fields and the standard
  library's types keep handles).
* **Reuse in place:** a value used once is handed over at that use instead
  of shared; a function whose record parameter goes into `{ p with … }`
  takes it owned; `xs ¨ f` hands the elements of a list nothing else holds
  to such an `f`. `with` then finds the only reference and writes in
  place: after the first step no record is allocated or freed.
* **`¨` without boxes:** over a list of numbers, each element reaches the
  function as it is; over a list of records feeding `+/` (or any fused
  expression), the records are read in the loop and nothing is built.

A chain of `¨` with pure functions is now one pass: `ps ¨ step ¨ step`
is `ps ¨ (p => step(step(p)))`, with no list between the steps, and each
record goes through all five steps while it is in the cache (updated in
place, the list's elements handed over). Rust (3.3×) is
close; what is left is making a million separate records (C has one
array of structs).

Making the records is now one fused parallel pass too, and in release
builds the records `main` holds at the end are not freed one by one (the
process exits next; debug builds still free all and check for leaks):
that freeing was two thirds of the time. All cores now match C (0.042 s);
one core is 2.2× C, the cost of separate records with headers and
reference counts against one array of structs.

### http: a hello-world server (faster than hyper on one core)

Each version is a server answering `Hello, World!`; a load generator
(`bench/http/load`, in Rust) sends 400,000 requests over 64 keep-alive connections,
16 pipelined per write, and checks every response. The time is the load
generator's; it runs on the same machine. Apple M3 Pro, 2026-11-13.

| Benchmark | C | Rust (hyper) | Mimic, 1 core | Mimic, all cores |
|---|---|---|---|---|
| http | 0.712 s | 1.523 s (2.14×) | **1.336 s (1.88×)** | **0.962 s (1.35×)** |

The C version is a floor rather than an HTTP server: one kqueue loop that
finds the end of each request and copies a fixed answer, without reading
the request line or headers. Against real servers, Mimic on one core
(about 300,000 requests a second) is ahead of hyper (260,000).

What it took:

* **keep-alive:** the server used to answer one request per connection
  (`Connection: close`); it now serves request after request on a
  connection, keeping pipelined bytes for the next request;
* **one write for pipelined answers:** while the next request is already
  read, answers wait and then leave together;
* the status line and `Content-Length` are written without printf.

All cores gain less (0.96 s) because the load generator shares the
machine; one server thread already keeps up with most of what it sends.

### json: encode and decode (1.10× C)

Build 300,000 records `{id, name, score, tags}`, encode them to one JSON
text (21 MB), decode it back into typed records, check them. C uses a
hand-written encoder and parser for this one shape (snprintf/strtod), Rust
serde + serde_json. Apple M3 Pro, 2026-11-13.

| Benchmark | C | Rust | Mimic, 1 core | Mimic, all cores |
|---|---|---|---|---|
| json | 1.238 s | 0.59× | **1.10×** | **0.79×** |

From 2.9× C (3.1 s of CPU) to 1.10×:

* `json::decode[T]` reads the text straight into typed values, following
  T's schema: no intermediate tree, no copied keys, strings without
  escapes taken from the text in one piece. On any error it re-reads the
  text the old way, so the messages are unchanged;
* integers are formatted and parsed without printf/strtoll, and decimals
  that are exact in a double (`0.5`, `123.456`) without printf/strtod;
* lists are encoded element by element in place (no boxing), strings in runs;
* `"item-{i}"` with an integer formats it straight to text.

serde_json is still faster (0.59×): it writes into one buffer with no
reference counts at all. All cores: only building the records runs in
parallel; encoding and decoding one text are sequential.

### ui: a 10,000-row list, frame by frame

`view` builds the screen of a 10,000-row todo list and `ui::diff`
compares it with the previous one, as `ui::run` does for every message;
each of 20 frames ticks one row. There is no C or Rust counterpart
(it measures Mimic's own ui module). Apple M3 Pro, 2026-11-13.

| Benchmark | Mimic, 1 core | Mimic, all cores |
|---|---|---|
| ui (20 frames), every row built | 3.483 s (174 ms a frame) | 0.786 s (39 ms a frame) |
| ui (20 frames), unchanged rows reused | **0.363 s** (including the first screen) | **0.226 s** |

Measuring it first took 250 ms a frame on one core. General compiler
work brought it to 174 ms: `≢` of a list reads its length; indexing a
list of records, strings or tuples is a bounds check and a load; list
literals of those are built in place with their elements moved in.
Then rows whose data did not change are not built again (decided
2026-11-13: automatic, nothing to write): `xs ¨ row` over a list of
values, with a pure `row` capturing nothing, keeps the last run's rows by
element (mim_each_memo), and an element that is the very same value gets
its old row back; `ui::diff` skips identical parts before even making
their paths. 3.48 s → 0.36 s for the 20 frames (about 10×).

### Performance and efficiency cores: nothing to change

The M3 Pro has 6 performance and 6 efficiency cores. Work is handed out
dynamically everywhere (loop chunks claimed one by one, fork-join tasks
stolen), so slower cores simply take fewer pieces. Asking macOS to run
the workers on performance cores (quality of service "user interactive")
changed nothing measurable (best of 14 runs: mandelbrot 0.275 → 0.272 s,
sum_of_squares 0.024 s both, fib 0.075 → 0.099 s): macOS already favours
them for a busy command-line program. Not adopted.

### Non-atomic reference counts: no gain

Reference counts are updated with atomic instructions, so values can be
shared between threads. Replacing them with plain increments and
decrements (unsafe across threads; a measurement only) changed nothing on
one core: json 0.90 s, tree 0.73 s, records 0.19 s of CPU either way.
Uncontended atomics cost about nothing on Apple silicon, and the compiler
already avoids most counting (borrowed parameters and bindings, moves,
values built in place). Not adopted.

### Link-time optimisation (F4): no gain

Linking the runtime into each program as LLVM bitcode (full LTO, so
runtime functions can be inlined) changed nothing measurable: fib,
nbody, sum_of_squares, prefix_sum and tree all stayed within noise
(±5%). The hot runtime paths (allocation, release, tag reads) are already
generated inline by the compiler. Builds stay as they are: a cached
runtime object, linked as is.

### Fork-join (F6): independent calls on all cores

Apple M3 Pro, 12 cores, 2026-11-13, best of 5 runs; the machine was busy
(load average about 10 from other programs), so all-core times are on the
slow side.

| Benchmark | C | Rust | Mimic, 1 core | Mimic, all cores |
|---|---|---|---|---|
| fib | 0.590 s | 1.04× | 1.02× | **0.18×** |
| mandelbrot | 2.968 s | 1.02× | 1.01× | **0.11×** |
| matmul | 0.871 s | 1.14× | 0.09× | **0.08×** |
| nbody | 0.209 s | 1.23× | 1.01× | 0.95× |
| prefix_sum | 0.552 s | 2.16× | 0.82× | **0.54×** |
| sort | 4.842 s | 0.15× | 0.07× | **0.03×** |
| sum_of_squares | 0.132 s | 1.62× | 1.04× | **0.23×** |
| tree | 1.578 s | 1.18× | **0.54×** | **0.15×** |

tree went from 0.96× / 0.74× to **0.54× / 0.15×**:

* `Node(make(d - 1), make(d - 1))` and `1 + check(l) + check(r)` fork and
  join: the big tree is now built and counted on all cores;
* small blocks are carved from per-thread 256 KB chunks with a shared pool,
  so threads never wait on `malloc`;
* values of 8-byte elements no longer carry a NUL byte: a two-field node is
  a 56-byte block instead of 112 (memory 474 MB → 238 MB);
* freeing a large value shares its subtrees out to the same pool;
* `match` borrows the fields it binds instead of retaining them.

### tree: allocation-heavy code (0.96× C)

Build and count binary trees: 64 trees of depth 16, then one of depth 22
(8.4 million nodes). Apple M3 Pro, 2026-11-13.

| Benchmark | C | Rust | Mimic, 1 core | Mimic, all cores |
|---|---|---|---|---|
| tree | 1.414 s | 1.13× | **0.96×** | **0.74×** |

From 2.3× C to 0.96×:

* a variant without fields (`Leaf`, `None`) is one shared value, never
  allocated again (half the nodes of a tree are leaves);
* records and variants are built inline, and fields that are already owned
  move in without a retain/release pair;
* `match` reads the tag and the fields in place;
* each thread keeps up to 2^18 freed blocks per size class, so a freed
  tree's nodes serve the next tree instead of going back to `malloc`;
* a compiled `¨` whose function can recurse times its first element and
  shares out the rest, even when there are only a few elements: the 64
  small trees now build on all cores (0.41 s → 0.11 s).

Still to do: the one big tree is built on one core (its two halves are
independent: general fork-join, roadmap F6), and Mimic's nodes take 64
bytes against C's 16 (memory 474 MB vs 136 MB).

### Single core within 10% of C on every benchmark

Apple M3 Pro, 12 cores, 2026-11-13. Best of 5 runs; the ratio is to C.

| Benchmark | C | Rust | Mimic, 1 core | Mimic, all cores |
|---|---|---|---|---|
| fib(38) | 0.512 s | 1.13× | 1.27× | **0.19×** |
| mandelbrot | 2.407 s | 1.15× | 1.09× | **0.11×** |
| matmul 1024² | 0.779 s | 1.00× | **0.09×** | **0.08×** |
| nbody, 1M steps | 0.172 s | 1.27× | **1.02×** | **1.03×** |
| prefix sum, 100M | 0.410 s | 2.48× | **0.98×** | **0.68×** |
| sort 10M integers | 4.396 s | 0.14× | **0.06×** | **0.03×** |
| sum of squares, 100M | 0.119 s | 1.64× | **1.01×** | **0.21×** |

Mimic is now at least as fast as Rust on every benchmark but fib,
and within a few percent of C on one core on all but fib and mandelbrot.

* **32-bit kernel indices.** When the program states a list's length and
  it fits in 32 bits (`⍳ 100000000`), a kernel computes with its index as a
  visibly small number, so LLVM works in 32-bit SIMD lanes, as C does
  (sum of squares 2.40× → 1.01×).
* **One-pass scans on one thread.** A scan running on one thread (or one
  chunk) skips the chunk-totals pass (prefix sum 1.45× → 0.98×).
* **Fused multiply-add by default.** Like C compilers, `a * b + c` in one
  expression may become one fused multiply-add; `--strict-math` turns it
  off for bit-identical results on every CPU (mandelbrot 1.18× → 1.09×).
* **fib**, measured after the table: **1.01×** C on one core (0.526 s vs
  0.518 s; Rust 1.10×) and 0.15× on all cores. Native recursion
  guards its depth so very deep recursion moves to the interaction-net
  runtime instead of overflowing the stack; a function of plain numbers
  now checks only right before it calls itself and, past the limit,
  starts the whole call over on the net (it is pure, and holds nothing on
  the heap), so calls that end the recursion pay nothing.

### Small lists and records in registers (nbody 8.6× → 1.09× C)

Apple M3 Pro, 12 cores, 2026-11-13. Best of 5 runs; the ratio is to C.

| Benchmark | C | Rust | Mimic, 1 core | Mimic, all cores |
|---|---|---|---|---|
| fib(38) | 0.527 s | 1.09× | 1.23× | **0.21×** |
| mandelbrot | 2.414 s | 1.15× | 1.18× | **0.12×** |
| matmul 1024² | 0.778 s | 1.03× | **0.09×** | **0.08×** |
| nbody, 1M steps | 0.172 s | 1.27× | **1.09×** | **1.09×** |
| prefix sum, 100M | 0.408 s | 2.49× | 1.45× | **0.69×** |
| sort 10M integers | 4.370 s | 0.15× | **0.08×** | **0.03×** |
| sum of squares, 100M | 0.122 s | 1.61× | 2.40× | **0.36×** |

nbody now runs as fast as C on one core and faster than Rust, with
the program unchanged. What got it there:

* **Lists of known length.** A list of numbers whose length the compiler
  can see (a literal, `⍳ 5`, elementwise results, up to 8 elements) has
  that length in its type, and functions are specialised on it. Such
  lists live in registers: no heap, no header, indexing checked against a
  constant.
* **Shaped and flat records.** A record built from such lists remembers
  their lengths. When all its fields are numbers or such lists, the record
  itself is a plain struct in registers; `Sys` (6 × 5 doubles) never
  touches the heap.
* **`evolve` as a loop.** With a step that keeps the state's type, the
  loop is compiled in place and calls the step as a typed function.
* **Full unrolling of short loops** of a known length (after inlining):
  indices become constants, as in C's `for (i = 0; i < 5; i++)`.
* Along the way: a value's static type now says how it is stored (a record
  field declared `[f64]` holds floats), indexing is one compare against
  the header, and allocation and freeing of short vectors are inline.

fib(38) also improved (1.90× → 1.23×) from the inline allocator.

### Smaller overheads (nbody 16.6× → 8.6× C)

Same machine, load average about 7:

| Benchmark | C | Rust | Mimic, 1 core | Mimic, all cores |
|---|---|---|---|---|
| fib(38) | 0.509 s | 1.08× | 1.90× | **0.35×** |
| mandelbrot | 2.475 s | 1.14× | 1.16× | **0.13×** |
| matmul 1024² | 0.794 s | 1.01× | **0.09×** | **0.08×** |
| nbody, 1M steps | 0.178 s | 1.23× | 8.98× | 8.56× |
| prefix sum, 100M | 0.425 s | 2.46× | 1.43× | **0.64×** |
| sort 10M integers | 4.485 s | 0.15× | **0.06×** | **0.03×** |
| sum of squares, 100M | 0.122 s | 1.63× | 2.48× | **0.38×** |

What changed:
* **Small loops run directly.** A fused loop that fits in one chunk calls its kernel directly, with its partial results on the stack. Larger ones still go to the thread pool.
* **A second free list** (blocks up to 64 bytes) recycles short vectors, small records and short strings per thread instead of calling `malloc` and `free`.
* **Fewer runtime calls.** Kernels read vector lengths, data pointers and the chunk size inline. Array reads in compiled code have a never-returning error path, so LLVM keeps array headers in registers.
* **nbody in Mimic** now computes each pair's `m / d³` once per step and uses it for x, y and z, as the C version does.

The rest of nbody's gap is the boxed small arrays and records that every step allocates.

### The suite with seven benchmarks

Same machine (Apple M3 Pro, 12 cores), load average 6–10, best of 5 after a warm-up. The ratio is to C:

| Benchmark | C | Rust | Mimic, 1 core | Mimic, all cores |
|---|---|---|---|---|
| fib(38) | 0.525 s | 1.14× | 1.96× | **0.31×** |
| mandelbrot 2000², 200 steps | 2.386 s | 1.16× | 1.17× | **0.12×** |
| matmul 1024² | 0.780 s | 0.99× | **0.09×** | **0.09×** |
| nbody, 1M steps | 0.199 s | 1.07× | 16.6× | 16.9× |
| prefix sum, 100M | 0.443 s | 2.45× | 1.45× | **0.65×** |
| sort 10M integers | 4.706 s | 0.14× | **0.07×** | **0.03×** |
| sum of squares, 100M | 0.130 s | 1.63× | 2.40× | **0.37×** |

Notes:
* **matmul.** Mimic's `⊠` uses the system's BLAS (Apple Accelerate here) instead of the triple loop the other versions run.
* **nbody is the weak spot.** It runs a million tiny steps over 5 bodies, with records and closures in every step. It started out about 13 000× slower than C. The fixes so far:
  * small `¨` loops run on the calling thread instead of waking the pool;
  * fused `¨` lambdas may capture records;
  * the fields of records of a known type are read directly, borrowed with no reference count.
  
  What remains is boxing and allocation per step: records and short arrays are heap values. Unboxed records and fewer reference-count updates are the next steps.

Changes for these results:
* **`math` module.** `math::sqrt`, the trigonometric, exponential and logarithmic functions, `pow`, rounding, `pi()` and `e()`. On known numbers each one is an LLVM intrinsic or a libm call, so it fuses into kernels.
* **`trail` and `gather` of `+ × max min` over numbers** run as a two-pass parallel scan without boxing: prefix sum 51 s → 0.64 s. Over a fusible expression, `trail` builds no input array at all.
* **`¨` on small inputs** times its first element and only spreads out the rest when that pays off.

### The suite, first run (`bench/run.py`)

Apple M3 Pro (12 cores), macOS 26.6, load average 6–10 (other work running), best of 5 after a warm-up. The ratio is to C. C and Rust run their straightforward sequential versions.

| Benchmark | C | Rust | Mimic, 1 core | Mimic, all cores |
|---|---|---|---|---|
| fib(38) | 0.556 s | 1.11× | 1.85× | **0.23×** |
| mandelbrot 2000², 200 steps | 2.607 s | 1.14× | 1.16× | **0.12×** |
| sort 10M integers | 4.726 s | 0.15× | **0.07×** | **0.04×** |
| sum of squares, 100M | 0.126 s | 1.64× | 2.47× | **0.37×** |

On all cores Mimic beats C on every benchmark. On one core it beats C at sorting and is close on mandelbrot. Where it is still behind:
* **fib on one core (1.85×)** runs through the interaction nets that make it parallel. Plain native code was 1.42× earlier (`--no-net`).
* **sum of squares on one core (2.47×)**: Clang knows this loop runs fewer than 2³² times, so it narrows the counter to 32 bits and computes `% 1000` in NEON vector registers. A Mimic kernel only learns its bounds when it runs. A 32-bit copy of each kernel loop would close this gap.

Fixes made while building the suite:
* **Sorting numbers** used a merge sort over boxed values: 24.4 s. It is now a parallel radix sort: 0.33 s on one core, 0.17 s on all cores.
* **Functions called from a fused `¨` kernel** went through the interaction nets once per element: mandelbrot took minutes. They now stay native.
* **Numbers written in the program** are constants inside kernels, so `x % 1000` is a multiply and a shift instead of a division. Kernels also tell LLVM that their indices are never negative, which drops the sign fix-ups of floored `%`.

### Phase F step 1: typed `¨` kernels and direct indexing

`xs ¨ f` with a pure `f` on numbers now compiles into the fused kernels: `f` becomes a native function on unboxed numbers, called (and usually inlined) inside one parallel loop, with no boxing and no temporary arrays. Lambdas may capture numbers and numeric arrays. `xs[i]` on a numeric vector reads the element directly after a bounds check, and falls back to the general path for errors and matrices.

20 million elements on the M3 Pro, best of 3. The C version is a plain `-O3 -mcpu=native` loop:

| Expression | Before | Now, all cores | Now, 1 thread | C, 1 thread |
|---|---|---|---|---|
| `⍳ n ¨ (x => (x × x + 7) % 1000) ▷ +/` | 1437 ms | **9 ms** | 63 ms | 59 ms |
| `⍳ n ¨ step ▷ +/` (a named function) | 1412 ms | **10 ms** | 61 ms | 59 ms |
| `⍳ n ¨ (i => xs[i] × 2) ▷ +/` | 7129 ms | **58 ms** | 131 ms | — |

So `¨` went from 24× slower than C to C's speed on one core, and about 6× faster on all cores. `¨` over records, strings or other boxed values still takes the general path.

### After M3 performance step 1: fusion, cheaper division, real loops

These are the showcase's compute benchmarks (`examples/showcase`, run with `make compare` and `make parallel`). Measured on the same M3 Pro under load average 9. Times are best of 3:

| Algorithm | C `-O3 -mcpu=native` | Mimic, 1 thread | Mimic, all cores |
|---|---|---|---|
| Mandelbrot (1000², limit 500) | 1.38 s | 1.41 s | 0.20 s |
| Primes below 3M (trial division) | 1.48 s | **1.43 s** | 0.32 s |
| Longest Collatz chain below 3M | 2.21 s | **2.14 s** | 0.33 s |
| π, Monte Carlo (10M points) | 0.07 s | 0.17 s | 0.03 s |
| π, integration (20M slices) | 0.09 s | 0.10 s | 0.02 s |
| **Total** | **4.81 s** | **4.61 s (≈ C)** | **1.04 s (4.6× faster)** |

Before this step the totals were 10.3 s on 1 thread and 1.7 s on all cores. The changes:

| Change | Effect |
|---|---|
| **Kernel fusion.** Elementwise chains, reductions, and `let`s used only inside them compile to one parallel loop with no temporary arrays. | Monte Carlo 0.96 → 0.17 s, integration 0.81 → 0.10 s |
| **Floored `%` with one division** instead of two | primes ≈ 2× faster |
| **`÷`/`%` by a power of two become a shift / mask** (exact for negatives) | Collatz step |
| **Self-tail-recursion without the native depth check** in optimised builds (LLVM turns it into a loop) | tight loops, same shape as C |

Results stay identical between 1 thread and all cores. A fixture runs every fused kernel with one element per chunk, to test that the partial results combine correctly.



### After M3 step 2: static types and unboxed scalars

Measured on an Apple M3 Pro (6 performance + 6 efficiency cores) under background load (load average 6–10). Times are best of 5. The code is unmodified Mimic with one annotation (`n: i64`):

```mimic
fn fib(n: i64) -> i64 {
    if n < 2 {
        return n
    }
    fib(n - 1) + fib(n - 2)
}
```

| fib(38) | Time | vs C |
|---|---|---|
| C `-O3 -mcpu=native` | 0.65 s | 1.0× |
| Mimic `--no-net`, 1 core | 0.92 s | **1.42×** (target ≤ 1.5× ✅) |
| Mimic nets, 1 thread | 1.07 s | 1.65× |
| Mimic nets, 2 threads | 0.69 s | 1.06× |
| Mimic nets, 4 threads | 0.31 s | **0.48×** |
| Mimic nets, 6 threads | 0.21 s | **0.32×** |
| Mimic nets, 12 threads | 0.12 s | **0.18×, 5.4× faster than C** |

The scalar group's targets, ≤ 1.5× of C on one core and < 1.0× on all cores, are both met for `fib`.

### History

| Milestone | fib(32), 1 core | fib(32), 12 threads | Main change |
|---|---|---|---|
| M2 phase 3 | 1.59 s | 0.38 s | every scalar boxed on the heap |
| M3 step 2 | **0.05 s** | **0.02 s** | static types; scalars in registers; hidden native depth argument |
| C reference | 0.03 s | 0.03 s (sequential) | |

### Earlier array-layer measurements (M2)

| Workload | Configuration | Time |
|---|---|---|
| 50M-element f64 arithmetic plus sum | 1 → 12 threads | 1.78 s → 0.59 s |
| `¨` over a costly pure function | 1 → 12 threads | 7.1 s → 2.1 s |

### Gaps that remain
* **Array kernels are not fused yet** (M3 step 7): each operation in a chain like `xs × xs + 1 ▷ +/` still makes a full pass over memory.
* **Elements are boxed on the way in and out of arrays.** Indexing and `¨` callbacks box and unbox each element.
* **Net-only overhead:** with 1 thread, nets cost about 16% more than plain native code.

Changed
- Checking runs on all cores: resolving constructors used as values, rewriting named arguments, the checks of each function, the analyses of effects and purity, lifting `arms`, and the rewrites of glyphs by type each take one function or module per task on every thread (`MIMIC_THREADS` sets how many; `1` is one thread). The messages and the program are the same whatever the number of threads. The effect analyses walk again only the functions whose callees' answers changed, not every function in each round: a 100k-line generated program 8.27 G → 7.59 G instructions to check on one thread, and 4.4 → 3.0 s on 8 threads (Apple M3 Pro). Type inference, the largest part left, still runs on one thread.

Gaps
- set gaps | checks no faster on 8 cores than on 1 | 0.4.10; 1.45× on 8 threads since par-check-0410 (every step but type inference and parsing one file split over the threads)

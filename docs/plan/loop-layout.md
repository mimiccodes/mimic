# Hot loops' code layout, and wall time settling the gate's ties (0.4.10)

Two items of 0.4.10, moved from 0.4.9 by the owner's decision of
2026-12-31, each with a study of its cause first.

## 1. Hot loops' code layout beyond an interpreter's

**The cause.** LLVM aligns a loop's first block to the target's preferred
loop alignment: 16 bytes on x86 and on Apple's cores. A hot loop of 20 to
60 bytes aligned to 16 bytes crosses a 64-byte line in some layouts and not
in others, so its speed moves with code before it that it never runs:
`regex`'s reduction tail, about 6% of cycles on an M3 with the same
instructions (#425), and `brainf`'s dispatch, 12 to 40% on x86 (#530,
fixed for dispatch loops in #641). Cold paths inside hot loops (index
failures, a list's growth) are already out of line: their calls are
`noreturn` or cold, and block placement puts them after the loop.

**What was tried before.** Aligning every loop to 32 bytes on x86 (#543):
`brainf` +9% on Zen 3 under Windows, `fib` +20% and `diff` +8 to 12% on
another machine, as the padding before a short loop entered at every call
ran each time.

**The study.** On corpus programs only (`bench/<name>/main.mim`, never
`bench/heldout`): the same compiler with and without the change, on the
Mac (instructions and cycles, `/usr/bin/time -l`), then `probe.yml` on
Linux, Windows and macOS. A loop whose cycles move with its instructions
flat is a layout case.

**Measured (2027-01-02).**

* Each innermost loop of at most 16 LLVM instructions asked for 64 bytes
  (`llvm.loop.align`): block placement's test did not keep the padding
  off the way in, which then ran at each entry: `fib` +22% and `diff` +17%
  instructions on an M3. Dropped.
* Every block no block falls into at a 64-byte line
  (`-align-all-nofallthru-blocks=6`): its padding is never run, so the
  instructions stay the same. `probe.yml` against dev, one core, 24
  benchmarks (run 53265683816): `regex` −2% Linux, −3% macOS, −3% Windows;
  `sieve` −8% and `kmp` −6% on Linux only, `brainf` −6% and `levenshtein`
  −7% on Windows only, `fib` +4% on Linux only; the rest within ±2%. At 32
  bytes (run 53265713576) nothing held on two systems (`regex` −3% Linux
  but +6% Windows). The price: machine code 27 to 49% larger (`fib`
  23.5 → 29.9 KB, `json` 102 → 143 KB, `huffman` 176 → 262 KB on macOS),
  undoing the smaller executables of 0.4.10 (the corpus's median 166.8 →
  144.5 KB on Linux).

**Outcome.** Not by default: a size cost of a quarter to a half for speed
within noise on most programs. Kept as `MIMIC_LOOP_ALIGN=nofall:6`, off,
for studies: with it on both sides of a comparison, a move that is only
layout goes away. What would pay is the same alignment for the hot
functions only (those cold.rs keeps on the full pipeline), which LLVM's
option, one for the whole process, cannot do: it needs block placement
told per function.

## 2. Wall time on AWS breaking the speed gate's ties

**The gap.** The gate fails on Linux on instructions (valgrind, over 0.5%)
and on macOS and Windows on wall time confirmed by retests. A wall-time
move with flat instructions is reported as "noise?" and decides nothing;
a macOS- or Windows-only move cannot be told from the shared runner's
noise.

**The step.** `bench/run.py --settle OLD names…`: the named benchmarks
built by both compilers and timed in turns on one core for many rounds
(at least 20, 10 s a side, at most 300), each one's median after/before
with its 95% confidence interval (the held-out report's statistics):
slower or faster beyond ±1% with the whole interval on that side, else a
tie. `.github/workflows/aws-settle.yml` runs it on an AWS machine doing
nothing else: both compilers built on GitHub's runners, the machine
(c7a.xlarge, or c8g.xlarge for arm64) only times, at most 45 minutes, not
spot, ended by the `done` job whatever happens and by aws-sweeper behind
it. About $0.10 a run, inside the owner's $10–40 a month.

**How the lead starts one.** Never from a pull request's branch (the AWS
role trusts only main and dev): a one-line pull request into dev that
changes `.github/aws-settle.request`, merged:

```
<commit after, 40 chars> <commit before, 40 chars> bench1,bench2 [type] [arch] [MIMIC_X=value …]
```

With the same commit on both sides and a `MIMIC_…` setting, it compares a
switch. The gate's report names the benchmarks to settle when it has a
"noise?" verdict. Optional: nothing runs it by itself, so no month can
spend more than the lead asks for.

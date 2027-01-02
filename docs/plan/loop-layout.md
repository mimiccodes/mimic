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

**The change measured.** `MIMIC_LOOP_ALIGN` (crates/mimic-codegen/src/loops.rs):
each innermost loop of at most 16 LLVM instructions after the optimiser is
given `llvm.loop.align` 64. Block placement keeps its own test (a loop it
takes for cold gets no padding; the padding of a hot one is run once per
entry to the loop, not per turn), so only small hot loops move. Measured
against the default; kept only if no benchmark's instructions rise over
0.5% (the gate's limit) and the wall times on all three systems are no
worse; otherwise closed with the numbers as the gap row's state.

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

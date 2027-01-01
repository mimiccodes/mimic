### 0.4.9 audit (2026-12-31)

Everything planned for 0.4.9 (its row above, the owner's decisions of 2026-12-29 and 2026-12-30 that name it, and the rows of [gaps.md](gaps.md) whose version names 0.4.9), checked against `dev` at eb3d12dd (release/0.4.9's commit): the commits since `Start 0.4.9-dev` (#585 to #624, with #613 closed unmerged by the owner's decision of 2026-12-30 (no measured gain), #603, #605 and #607 throwaway tests of the speed gate, #587, #588, #590, #593 BENCHMARK.md and docs only, and #622 and #625 requests for the AWS measurement), their fixtures and the `changes/` fragments' gap rows. **Done** means the plan's words are met; **Moved** only where the owner approved it or where this audit proposes it (marked "proposed"). Wall times against the 0.4.8 release come from the speed probe, run 52886494743 (`dev` at 702b40ee with `base=v0.4.8`, both compilers built on the same machine, three systems); the runners report no hardware counters (`perf stat` on run 52886499327: not supported), so the counted instructions are the Apple M3 Pro's, the 0.4.8 release's compiler against the nightly built from 702b40ee. #623 and #624, merged after, change CI and fix five bugs; no speed path.

**The speed goal.** The held-out set on one core on a dedicated AWS c7a.4xlarge (AMD EPYC 9R14): at 702b40ee geometric mean **1.18× C**, slowest `brackets` 2.17× (run 52894623916); at eb3d12dd (release/0.4.9) **1.18× C**, slowest `brackets` 2.18×, then `polynomial` 2.11× (run 52978543770; against the system C compiler 1.13×). Met: 1.18× against 0.4.8's 1.22×, none above 2.5×. At 0.4.8: geometric mean 1.22× C, slowest `polynomial` 2.24×. The step's target: unchanged or better.

**Targets of the step**

| Target | Status | Evidence, and what is left |
|---|---|---|

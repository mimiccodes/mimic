## 0.4 — Fast by default, and a richer vocabulary

The compiler gets a real optimizing core, so speed comes from general analyses instead of recognised shapes (every slowdown found while building the 0.3.16 benchmarks was a program shape the compiler did not know), and the language gets the array vocabulary that graphics, networking, systems and quantum code build on. Nothing in existing programs changes: diagnostics stay warnings, and `i64` results stay exactly what they are. The goal for the stage, on every benchmark and on macOS, Linux and Windows: within 1.2× of C on one core, and at or ahead of Rust + Rayon on all cores, each benchmark reported as a share of what the machine can do. And the promise must hold for programs nobody tuned the compiler on: a **held-out set** of programs written plainly, the way a newcomer would, is measured at every 0.4 release and never used to tune anything (a slow spot it shows gets a corpus program of its own to tune on, and a gap row with the 0.4 step that closes it); at the end of the stage its geometric mean is within 1.5× of C on one core, with no program above 3×. Design notes: [docs/design/ir.md](design/ir.md) and [docs/design/vocabulary.md](design/vocabulary.md). Every decision of the owner for the stage, dated and newest first: [docs/decisions.md](decisions.md).

**Order inside each step** (approved by the owner, 2026-12-30): a step's items are done in the order they depend on each other, not the order they are listed in: the runtime as bitcode before profile-guided optimization, the kind check, code layout and inline reference counts (0.4.9); the speed gate before any further speed work (0.4.9); the flat-array IR, its arenas and parallel passes before the analysis framework's core; the docs split first in 0.4.10; the analysis framework's core before the loop work built on it (0.4.11); the old code generator removed before the one view representation and before the framework is finished, and reference counts as in Perceus before the step arena they are designed with (0.4.12). Every item has a measurable "done when" in its row.

**Rules for the rest of stage 0.4** (approved by the owner, 2026-12-30):

* New work goes into the Mimic IR only, never into the old code generator.
* The checkpoint halfway through each step reports its pace; the owner decides between spending more and ending the step later. Nothing is dropped.
* The random programs run on a pull request only when it touches the compiler's paths, and a run made out of date by a newer push is cancelled; the scaling and core-scaling runs are nightly or for a release, on AWS.
* Experiments with the e-graph rewriter and superoptimisation run on AWS only.
* The accounts and keys the ecosystem needs (signing, the package registry, the Marketplace and Open VSX, a security contact) are prepared by the lead; the owner does the account steps in 0.4.16.

**Steps added on 2026-12-30** (approved by the owner): 0.4.10 (build time and every platform), 0.4.11 (loops and checks), 0.4.12 (one IR) and 0.4.16 (tools and editors). The steps planned before keep their contents under new numbers: 0.4.10 is now 0.4.13 (its removal of the old code generator 0.4.12), 0.4.11 is 0.4.14, 0.4.12 is 0.4.15 and 0.4.13 is 0.4.17, the stage's last. The audits of released versions below keep the numbers of their time.

| Version | Contents | Done when |
|---|---|---|

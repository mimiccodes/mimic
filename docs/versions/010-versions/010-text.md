# Versions

Mimic follows [Semantic Versioning](https://semver.org): `MAJOR.MINOR.PATCH`.

* **Before 1.0**
  * Each minor version (`0.2`, `0.3`, …) is one **stage** of the plan below.
  * `X.Y.0` is the stage's first release. Each patch `X.Y.1`, `X.Y.2`, … adds the next **step** of the stage, together with fixes.
  * A minor version may change the language or the standard library; the changes are listed in [CHANGELOG.md](../CHANGELOG.md).
  * A release made only to fix a bug takes the next patch number, and the steps after it move up by one.
* **From 1.0**
  * Nothing that compiles under `1.x` stops compiling or changes meaning in a later `1.y`.
  * Patches only fix bugs. Breaking changes wait for `2.0`, or for an edition chosen per project in `mim.mim`.
* **Mimic 1.0** has two properties:
  * **Self-hosted:** the compiler is written in Mimic and builds itself.
  * **Every target LLVM can generate code for:** every operating system, CPU architecture, SIMD extension and GPU, each at the [tier](#targets-at-10) it can be tested at.

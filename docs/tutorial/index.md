---
title: Learn Mimic
description: A guided tour of Mimic, from your first program to parallel code, C libraries and cross-compiling.
order: 0
---

# Learn Mimic

Mimic is a compiled language for programs that should be **fast without effort**. Its main traits:

* **Array-based.** Whole arrays are values. `prices × 1.2` updates every price at once.
* **Parallel by default.** You never mark code as parallel. The compiler runs everything that can safely run at the same time across all your cores.
* **Memory safe.** It has no garbage collector and no manual freeing. Values are immutable unless you say `mut`.
* **Loop words first.** Iteration is written with array operations and a handful of loop *words*; plain `for` and `while` loops are there for work that goes step by step.
* **One binary.** `mimic` contains its own LLVM, Clang and linker. It builds native programs for macOS, Linux, Windows, iOS, WebAssembly and more, with nothing else installed.

## How to use this guide

The chapters build on each other, so read them in order the first time. Every example that shows output is a complete program you can paste into a file and run with `mimic run file.mim`. The outputs shown are checked against the real compiler.

| # | Chapter | You will learn |
|---|---|---|
| 1 | [Getting started](01-getting-started.md) | Install, your first program, `mimic run` |
| 2 | [Values and functions](02-values-and-functions.md) | Numbers, `let`, `fn`, `if`, string interpolation |
| 3 | [Arrays and glyphs](03-arrays-and-glyphs.md) | Array operations, glyphs ↔ words, pipelines |
| 4 | [Loops and loop words](04-no-loops.md) | `¨`, `gather`, `trail`, `evolve`, `settle`, `arms`, recursion, `for`, `while`, `break` |
| 5 | [Records, unions and match](05-records-unions-match.md) | Your own types and pattern matching |
| 6 | [Strings, lists and maps](06-strings-lists-maps.md) | The standard library |
| 7 | [Errors without exceptions](07-errors.md) | `Option`, `Result`, `let … else` |
| 8 | [Functions as values](08-functions-as-values.md) | Lambdas, closures, operators as values |
| 9 | [Generics](09-generics.md) | `Option[T]`, `fn first[T]`, generic types |
| 10 | [Parallel by default](10-parallel-by-default.md) | What runs in parallel, and why it is safe |
| 11 | [Projects and modules](11-projects-and-modules.md) | `mimic create`, `mim.mim`, modules, `pub`, libraries |
| 12 | [Calling C](12-calling-c.md) | `extern "C"`, importing headers, callbacks, declaring effects |
| 13 | [Building for other platforms](13-targets.md) | `--target`, `--cpu`, `mimic targets` |
| 14 | [Tooling](14-tooling.md) | `check`, `explain`, `--fix`, JSON diagnostics |
| 15 | [Arrays in depth](15-multidimensional-arrays.md) | Matrices, reshape, transpose, `m[i, j]`, fast matrix products |
| 16 | [Files and the outside world](16-files-and-programs.md) | Arguments, environment, stdin, files, directories, paths, time, random numbers, running programs |
| 17 | [Networking](17-networking.md) | The `http`, `ws` and `tcp` modules: HTTPS, servers, routes, WebSockets, sockets |
| 18 | [JSON](18-json.md) | `json::encode`, `json::decode[T]` into your records, raw strings, a JSON API |
| 19 | [Tasks and channels](19-tasks-and-channels.md) | Background tasks, `chan::new[T]()`, a worker, a WebSocket chat room |
| 20 | [Interfaces](20-interfaces.md) | `view(state)`, `update(state, message)`, `ui::run` in the browser, a to-do list |
| 21 | [The array core](21-the-array-core.md) | `⍋ ⍒` grades, `⍸ ∊ ⊐` finding, `⊇` and `xs[is] = vs`, `» « ⊖` shifts and rotation, `⊤ ⊥` bases, `√`, `⌸` and grouped totals, `⍷` runs, `↕` windows, `⌺` stencils, slices, `⍤` rows, `∘. ∙` products, `⌹` solving |
| 22 | [Numbers](22-numbers.md) | Complex numbers (`3j4`, `c128`, `c64`), `math::re`, `im`, `conj`, `abs`, `arg`, `⊗` tensor products, `†` the adjoint, `math::fft`, `linalg::` (LU, QR, Cholesky, solve), `stats::` |
| 23 | [Bits and bytes](23-bits-and-bytes.md) | Bit syntax `⟪…⟫` / `<<…>>`: bytes built from their fields and taken apart in `match`, `let` and `if let`; widths in bits, `u16le`, `bytes(n)`; records of sized numbers |

For the complete rules, see the reference in [`docs/`](../): [syntax](../syntax.md), [standard library](../std.md), [FFI](../ffi.md), [targets](../targets.md) and [CLI](../cli.md).

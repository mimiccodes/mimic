---
title: Mimic IR design (stage 0.4)
description: The intermediate representation between the syntax tree and LLVM, the passes over it, and how the compiler moves onto it.
---
# Mimic IR design (stage 0.4)

**Status: draft for review.** The plan for step 0.4.1 in [versions.md](../versions.md), and the base of steps 0.4.2 to 0.4.13.

## Why

Today the compiler goes from the syntax tree straight to LLVM, with a special case for each shape it knows how to make fast. Every slowdown found while building the 0.3.16 benchmarks was a shape it did not know: a `match` with a `panic` arm typed as dynamic, a tuple built per pixel, a list copied every step of a state machine, a small helper sent to the interaction nets. Each fix added another special case; the next program found the next one.

An intermediate representation (IR) is where general analyses run instead: ownership, escape analysis, loop forming, fusion, range analysis and the choice of where code runs, each written once and applied to every program shape. Rust (MIR), Swift (SIL), Lean (λRC) and Koka are built this way.

## Shape

**Three levels, lowered in order, one data structure:**

1. **Array level:** what the program says, with types. Array operations are single operations with a function region: `map`, `reduce`, `scan`, `keep`, `gather`, `stencil`, `windows`, `outer`, `inner`, `sort`, `grade`. Fusion, parallelism and the choice of CPU, SIMD, GPU or nets happen here.
2. **Loop level:** array operations become loops and kernels; records, tuples and small lists become their fields; ownership operations are explicit (`dup`, `drop`, `reuse`).
3. **LLVM IR:** from the loop level, almost one to one.

**Structured control flow:** `if`, `match`, loops and array operations are operations with regions (blocks inside them), not jumps between blocks. That is what lets nets (switches) and GPU kernels (no arbitrary jumps) be made from the same IR, and keeps loops easy to find.

**SSA values:** every value is defined once; a `let mut` becomes a new value at each assignment.

## Types

The checker's types, made exact (no `Dyn` unless the program is dynamic, and then the IR says where and why, for the 0.4.4 warnings):

* Scalars: `i8 … i64`, `u8 … u64`, `f32`, `f64`, `c64`, `c128`, `bool`, `char`.
* Lists of a known small length (in registers), lists of any length, matrices and higher ranks.
* Records, tuples and variants, with their layout chosen per use (in registers, on the stack, packed, flat in a list).
* Text, maps, sets, closures, C pointers.
* `dyn`: a value whose type is known only at run time.

## Effects

Each operation and function carries one of today's effect levels: **pure**, **concurrent** (may overlap with other concurrent work), **ordered** (keeps its place among effects), **sync**. Passes may reorder, merge, duplicate or run in parallel only what the levels allow; `mimic why` reads its reasons from them.

## Ownership (0.4.2)

* Values are reference counted, as today; the IR makes it explicit with `dup` (retain) and `drop` (release).
* A pass in the style of Perceus inserts them from liveness: a value is dropped right after its last use, and its last use **moves** it.
* **Borrowing** is inferred per parameter: a function that only reads a value borrows it (no `dup` at the call).
* **Reuse:** a `drop` of a value whose memory fits what is built next becomes a `reuse` token; with the only reference, `{ s with … }`, `push`, `put` and a map over a list write in place. This replaces the pattern rules in `owned.rs` and also applies to debug builds.
* Interaction nets keep their meaning: DUP and ERA on an array handle are `dup` and `drop`.

## Passes, in order

1. **Lowering** from the checked syntax tree (one function at a time).
2. **Inlining** of small and single-use functions and lambdas.
3. **Specialisation** on types (as today) and on small constants where it pays (sizes known at compile time).
4. **Ownership:** liveness, `dup`/`drop`, borrowing, reuse.
5. **Fusion** of array operations (today's chains, plus the new vocabulary), across function boundaries once inlined.
6. **Placement** (0.4.10): one cost model picks a fused kernel with SIMD, fork-join, interaction nets, a task, or (from 0.5) the GPU, from sizes, work per element and profiles.
7. **Loop forming:** `evolve`, `settle` and tail recursion become loops; array operations become kernels.
8. **Scalar replacement and escape analysis** (0.4.3): records, tuples and small lists that do not escape become registers or stack slots.
9. **Range analysis** (0.4.4): bounds checks and floored-division corrections proved unneeded are removed; integers narrowed in machine code where results do not change.
10. **Emission:** LLVM IR for the CPU; kernels for the GPU backends; nets for the net runtime.

Each pass can be printed (`mimic build --emit-mir`, per level) and the IR verified after each pass in debug builds of the compiler.

## Interaction nets

Pure functions are translated to nets from the array level (today from the syntax tree); structured `if`/`match` map to net switches. The net runtime, `.mnet` files and `mimic net show`/`trace` do not change. Whether a function runs on nets is the placement pass's choice: recursive, irregular or lazy work, where nets are strongest.

## GPU kernels

Kernels for Metal today, and for Vulkan, CUDA and ROCm in the stages after 0.4, are emitted from fused array operations at the array level: one source for every backend, already typed and fused, with flat layouts.

## Moving the compiler onto it

* **One function at a time:** a function the IR can lower goes through it; anything else uses today's code generator, until every construct is covered. Each step stays releasable.
* **The tests are the gate:** every golden test, the WASI and net fixtures, and every benchmark within ±3% (and faster where the IR's analyses apply), on macOS, Linux and Windows.
* **At the end of 0.4.1** today's code generator is removed: `fuse.rs`, `forkjoin.rs`, `simd.rs`, `owned.rs` and the codegen in `lib.rs` become passes or emission over the IR.

## Progress

* **Step 1 (0.4.1-dev):** the `mimic-ir` crate: types, values and regions, a printer and a verifier, and lowering for functions of plain numbers and truth values (literals, parameters, `let`, operators, `and`/`or` as `if`, `if`, calls). The code generator emits such a function's body from its IR, with its own operators and calls, so results do not change; anything else, and any function where calls run in parallel, takes the old path. `MIMIC_IR=1` turns it on (off by default for now), `MIMIC_IR=print` also prints each function's IR, and CI runs every fixture through it on Linux.
* **Step 2:** values kept in registers: short lists (1 … 16 numbers or truth values) and tuples and records of numbers, truth values and such lists (64 numbers at most, the code generator's rule). They are made (`(a, b)`, `[x y z]`, `R { … }`), read (`.field`, `.0`, `xs[2]`), changed (`{ r with … }` of a variable) and taken apart (`let (a, b) = …`), and passed to and returned from functions. Operators stay on single values: on lists they work element by element, which comes with the array operations.
* **Step 3:** `evolve` and `settle` as loops: one structured operation with the state as a value the loop defines (a number or a value kept in registers), the step's and `done`'s lambdas as its regions (what they use from outside is simply in scope), `done` asked before each step and a negative count stopping the program, as before. Loops nest.
* **`match`** on numbers, truth values and values kept in registers: literals (negative numbers, floats, truth values), alternatives that bind nothing, ranges, tuple and record patterns, `as`; each arm's test computed without effects, then the arm or the next as `if` regions. Guards, and patterns on lists, variants and text, take the old path; so does a `match` whose last arm may not match.
* **Step 4a:** lists read: a list of i64, f64 or bytes passed in (a parameter, or one handed on) is an IR value; its length and its elements (one bounds check, the same message) are IR operations. The IR makes and frees no list yet: a call giving a list keeps the old path. A binary search over a list (`lower` in `topo`, `bfs`, `pagerank`) goes through the IR.
* **Step 4b:** lists the IR owns: a call giving a list hands it over, and an `if` yielding lists yields an owned one (a borrowed branch retained); an owned list is released at the end of the region that made it, unless that region yields it (it moves out). Lists passed in stay borrowed. A list as a loop's state keeps the old path. This is the first reference counting in the IR, deliberately simple (released at the region's end, not at the last use: that is 0.4.2's analysis).
* **Embedding:** an expression the IR does not cover yet (a map, a reduction, a call of the runtime, `print` …) no longer keeps its whole function off the IR: it becomes one `embed` operation, compiled by the old path where it stands, the variables it reads given as the IR's values (lent, in slots of their own). Each kind of expression then moves into the IR as an operation of its own. A list the IR owns is lent to a call (a callee that takes it over gets its own reference), and released by the IR as before. `MIMIC_IR_ONLY=text` sends only the functions whose path holds `text` through the IR, to find where a difference comes from.
* **Sinking:** an instruction that cannot fail and has no effect, which only one branch of a later `if` uses, moves into that branch (the old path compiles a `let` where it is used; LLVM may otherwise turn the branch into selects and compute both sides: pip was twice as slow). `and` and `or` are emitted as a branch past the right side, as the old path does.
* **Lazy lets:** a `let` of a list used only inside later array expressions (`let xs = ⍳ n % k` then `xs × xs ▷ +/`) is never built: lowering asks the code generator (the old path's own test, through `Hints`), and each embedded expression that reads it carries its expression, fused where it is read as before. Without this the IR built it (sum_of_squares: a hundred million numbers); for a while such a function kept the old path.
* **Reductions:** `+/ ×/ ⌈/ ⌊/` of a list of numbers the IR holds (a parameter, a call's result, …) is an operation of its own, `reduce`, compiled as the fused engine's kernel over that one list (SIMD, split over the cores) instead of the runtime's generic call, its result unboxed; `⌈/` and `⌊/` of an empty list stop the program as before. Over an array expression it stays embedded, fused by the old path; so does `≢` of one (counted, not built).
* **Element by element, and fusion:** a list computed element by element (`⍳ n`, `xs × 2`, `xs + ys`, `-xs`, over i64 and f64) is a `map` of a `tree` (list elements, numbers, `⍳`, operators); a reduction takes a tree too, so `⍳ n % k × 2 ▷ +/` is one loop. A pass (`fuse`) moves a map that only maps and reductions later in its region read into them: read once, or small (at most 8 operations) and read several times, as the old path's lazy lets; else it is built once. A lazy let read by a tree is substituted there, with the variables as they were where it was bound. The fused engine compiles each tree (SIMD, split over the cores, the GPU), with the old path's semantics (lengths that differ stop the program). A map with a function (`xs ¨ f`, a pure `f` on numbers, as the old path's own test says through `Hints`) is a tree's leaf of its own (`ast`): the engine builds its call inside the IR's loop from its syntax, with its SIMD and GPU versions, so `(⍳ n ¨ f) × 2 ▷ +/` and `let ys = xs ¨ f` then `ys + xs ▷ ⌈/` are one loop each.
* **Inlining before fusion:** a call of a small helper (a user function whose body is one expression, not the function itself, at most 4 calls deep) giving a list element by element is lowered in place, its parameters the arguments (each evaluated once, as the call would): `fn sq(xs) { xs × xs }` then `sq(v) ▷ +/` is one loop, no list built. The inlined body is recorded as a step's is (`ctx`, an entry of `inlined`): an embedding or a `¨` leaf in it is compiled with the callee's types, and lowering asks the code generator about its syntax with them (`Hints::enter`), so a helper like `nbody`'s `pulls` (`⍳ 25 ¨ (k => … cube(s, …))`) is inlined where it is used; a call in it is still kept as it is. A statement that is itself a call of such a helper (its arguments calling nothing) does not count against the rule that a block calls functions in one statement at most (the code generator would gain little running one apart); a helper called inside a lambda counts as any call (else `nbody`'s step, split into embeddings, ran 16% slower).
* **On by default:** with embedding, most functions go through the IR, with the same output for every fixture and the same speed (a dozen benchmarks within ±2% on one core); the IR is on by default, `MIMIC_IR=0` turns it off, and CI runs every fixture both ways while the old path remains.
* **A loop's step inlined:** a step lambda that only calls a user function (`s => step(s, px)`) has that function's whole body lowered in place, its parameters the arguments, so the loop's state is the step's own value and later passes see what the step does with it (a record's fields, a list's length) instead of a call. Unlike inlining before fusion, calls and embeddings inside the body are kept: each records the inlined body it is in (`ctx`, an entry of the function's `inlined`), and the code generator compiles it with that function's types, module and name. A body the IR does not cover (a `return`, an expression left to the old path that would take over a variable) leaves the call as it was. `MIMIC_INLINE_STEPS=0` turns it off, to compare.
* **Escape analysis (`escape.rs`, after ownership):** a list of i64 or f64 a `map` makes, of a length known when compiling (`⍳ 25`, a literal, another such list; else a block of 256 elements, for a short list) and only read in the function (its length, an element, a map or reduction over it, `join` and `concat` pieces, a pure call or embedding giving a number, a truth value, nothing or a value in registers), lives on the function's stack (`Function::stack`, up to 64 KB a function; 4 KB on targets without stack probing). Anything that could keep it is an escape: a region's result (returned, chosen by an `if`, a loop's state), a record, `with`, parts, a loop's start, `put`/`push`/`concat` onto it, a call or embedding giving a value on the heap or with effects (a channel's send). The code generator lays the list out in an entry-block block as a list on the heap is, its count immortal: every move, drop and retain stays as it is and does nothing to it (LLVM folds the release away). The length is checked when running (at once when the code generator knows it; else in a call, `_mimic_stack_vec`, whose result LLVM knows aliases nothing, as a new list's: a phi of the two lost that, and huffman's encoder ran 13% slower), and a longer list is made on the heap as before, so the length known when compiling is only a guess. A function that may call itself again before it returns (a cycle of the call graph, through other functions, lambdas, or a function value not known when compiling) keeps none: every frame would hold its blocks, and a recursion 20,000 deep inside a parallel `¨` (32 MB worker stacks) ran out. A call or embedding is pure for this only if it calls no function value not known when compiling (a parameter, a closure in a variable) and no function that calls its parameters. A function holding stack lists probes its stack past a page (`probe-stack`, LLVM probing only a frame larger than that, whatever its blocks add up to; Windows does so itself). A list on the stack makes a function worth compiling through the IR, except one whose embedded expressions hand values on to each other (`nbody`'s `step`: through the IR, its pulls on the stack, it was 16% slower on an Intel Xeon, 5-14% faster elsewhere; it stays on the old path, its pulls on the heap).
* **A list loop in registers:** a loop whose state is a list of i64 that its regions only measure (`len`), read (`index`) and change by `push`/`put` handed it at its last use, each change's list the next one's and the last the state the step yields (`list_in_registers`), keeps the list's pointer, length and room as loop variables of their own: the list is made held once and of i64 before the loop (`mim_own_i64`), a step checks no count and reads no header, and the length is written back into the header when the runtime is called (to grow the list, or to stop the program) and when the loop ends. Each step's header traffic (a count read with acquire, the kind, the length read back and written) cost 8 to 10 ns on an M3 even with every check succeeding; with the header in registers, 200 million pushes take 0.60 s instead of 2.08 s.
* **A record loop in registers:** a loop over a record whose regions only read its fields (a list field only measured and read, borrowed in the step so it is read before the record changes) and whose step makes the next state by `with`s handed it at its last use, through `if`s whose branches each do so (`record_in_registers`), keeps each field as a loop variable of its own: a number in a register, a list as a list loop in registers keeps it (pointer, length, room). Before the loop the record is made held once and taken apart (its lists taken out, each made held once and of i64); a `with` replaces a number, replaces a list (the old one released) or changes it in registers (`push`, `put`, a short list appended number by number; a longer `concat` or a fill through the runtime, the header written first and read back after); an `if` merges its branches' fields with a phi each; after the loop the record is put back together. With the step inlined, a loop over `{ i, out }` pushing to `out` runs 200 million steps in 0.56 s instead of 2.1 s (C: 0.38 s). Only records whose fields are all raw numbers or lists of i64 qualify for now.
* **A function calling itself, inlined as a loop in a step:** in a step whose record is kept in registers, a call of a function that calls itself only last, its record first and given back, its other parameters numbers (a heap's `sift_down(s, k)`), is lowered as a loop over the record (`Lower::tail_loop`): its other parameters are carried as fields after the record's own (with a truth value first, set where the function returns instead of calling itself), read and written as fields, a call of itself the next state, anything else it gives the last. The record's fields stay the registers the step keeps them in through it, so a swap in a heap is two loads and two stores, no count, kind or length read. Kept only where the step's loop does keep its record in registers (`tail_loops_ok`): else the function is lowered again without (the call as before). The record loop also takes an `if` that only reads the record (`l < s.size and s.heap[l] < s.heap[k]`) and a branch giving the record back unchanged (`if v < 0 { s } else { … }`). `paths`' search on one core (M3): 0.23 s → 0.20 s.
* **Tuples a function returns, and steps whole:** a function returning a tuple that holds values on the heap, written out as its body's last expression (`(bytes, counts)`), is lowered: the tuple is a record of its own kind (made as the code generator makes a tuple), and the version giving its parts returns them without making it. In a loop's step, a call handed a record (`took(s, p, 4)`) has its body lowered in place too, so the state never leaves the step. `concat(field, push(a, x))` and `concat(field, concat(a, b))` in a `with` append `a` then `x` (or `b`) instead of making the list in between. An expression left to the old path that reads a record kept in registers is given the record put together (its lists checked as held once after it); one that reads only number fields (`s.run`) is given those alone. `qoi` on one core: 0.18 s → 0.14 s (C: 0.07 s). `MIMIC_REG_LOOPS=0` (or `rec=0`) turns the loops in registers off, to compare.
* **Next:** the array operations (map, reduce, scan, filter) and fusion as IR passes, replacing their embedding (a `let` of a list used only inside array expressions is fused by the old path and built by an embedding: to settle before the IR is on by default); then inlining, lambdas compiled per use and constants built once, and the IR on by default.

## Risks

* **Size:** today's code generator is over 10,000 lines; the move is weeks of work. Moving one function at a time keeps value arriving early.
* **Regressions:** each special case today encodes a lesson; each must reappear as a general pass or a test. The 0.4.0 corpus and the golden tests are the gate.
* **Compile time:** more passes cost time; the IR caches per function, and incremental compilation (0.12.3) builds on that.

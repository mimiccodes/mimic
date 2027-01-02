# The IR as flat arrays, and one analysis framework (0.4.11)

The first item of [0.4.11](../versions.md#step-0-4-11): the IR stored as flat
arrays with numeric ids, in arenas, its passes run in parallel; on that base
the core of one analysis framework (value ranges, escape, aliasing,
mutability and ownership computed over the IR together, to a fixed point, on
bitsets, by worklists that revisit only what changed). The loop work of
0.4.11 (index sets split at their edges, versioning, interchange, fused
loops) builds on it: each of those needs to ask "what is the range of this
index", "does this list escape", "may these two lists be the same" of any
value, cheaply, after any pass.

## Where the IR stands (0.4.10)

**Storage** (`crates/mimic-ir/src/lib.rs`). A function is a tree: a
`Region` owns a `Vec<Inst>`; an `Inst` is a value number (`Val(u32)`, dense
already: `Function::values` counts them), a type, an `Op` and a source span;
an `Op` owns its operands inline (`Vec<Val>` in calls, records, packs), its
pieces and trees (`Join`, `Map`, `Reduce`: boxed trees), and its regions
(`If`, `Loop`: `Region`s by value). Values are numbered; instructions and
regions are not: an instruction is found by walking the tree.

**Passes** (`lower.rs`, `passes`): `fuse`, `append`, `sink`, `reuse`,
`fold`, `join`, `own`, `escape`, one function at a time, each rebuilding
what it needs from scratch:

| Pass | Facts it computes | How |
|---|---|---|
| `reuse` | the defining op of each value, use counts | `HashMap<Val, Op>` of every op **cloned**, `HashMap<Val, usize>`, rebuilt in a loop until nothing is swept |
| `fold` | the same | the same maps again |
| `fuse`, `join`, `append` | use counts | `Vec<u32>` (dense: the model to follow) |
| `own` | last use of each owned value, field borrows | for each owned value, a backward scan of its region, each instruction's operands collected into a new `Vec` and its inner regions walked whole (`mentions`) |
| `escape` | where each list flows, whether anything may keep it | for each candidate and each value it flows to, a walk of the whole function |
| `copies` (`mimic check --copies`) | why a change copies | walks again, after `own` |

**Consumers in the code generator.** `ir.rs` emits LLVM IR from the tree
and computes its own facts while it goes: value ranges (`ir_ranges`,
`ir_ranges0`, one forward pass, a loop's variable given a range by
`loop_ranges`), constants (`ir_consts`), the elements' range of a list
(`ir_elems`), lists kept in registers (`regs.rs`, `list_in_registers`,
`record_in_registers`), rows changed in place (`row_changes`), texts
(`chars.rs`, `ir_dual_vals`). Each is a `HashMap<u32, …>` filled during
emission, saved and restored around inlined bodies. `range.rs` works on the
syntax tree, not the IR. Aliasing is nowhere explicit: `reuse` keys reads by
value identity, `own` keeps a list of field aliases per region.

**Recomputation.** About 40 places find a value's definition by scanning a
region (`insts.iter().find(|i| i.dst == v)`), about 50 ask whether an
instruction reads a value by collecting its operands into a new vector
(`op.operands().contains(&v)`), and `Region::mentions` walks every inner
region for each question. In `own` and `escape` those questions sit inside
loops over values: quadratic in a function's size.

**Threads.** Lowering and the passes run inside the code generator's
emission of each function, on its thread: `Hints` is the code generator
itself (`&mut`), and a `Function` is not `Send` (it holds `*const Expr` into
the syntax tree and `Rc<Spec>`).

**Cost** (`mimic build --timings`, one thread, a generated program of 10,484
lines made of the corpus's programs, as the compile-time job makes it):

| Build | Total | lower to llvm ir (the IR runs here) |
|---|---|---|
| release | 98.8 s | 0.96 s (1.0%) |
| debug | 2.9 s | 1.04 s (35.6%) |

In a debug build the IR is a small part of that phase. A profile of the
debug build of a 40,000-line program of the same kind (macOS `sample`, one
thread), in samples of 1 ms, emission of every function being 6,054:

| Part | Samples |
|---|---|
| lowering to the IR, passes included | 1,248 |
| of which the passes | 674: `own` 156, `join` 151 (130 of them the quadratic search of `split`), `reuse` 147 (its cloned maps 46), `fold` 73, `escape` 58, `sink` 26, `fuse` 24, `verify` 19, `append` 10 |
| emission of LLVM IR from the IR (`ir_body`) | 4,377 |

So the IR's own analyses are about 1% of a debug build of code like the
corpus's: small functions, where a quadratic pass costs little. What the
flat layout buys is less their time today than what the loop work can ask
of them (a fact of any value, after any pass) without a walk per question,
and a function of thousands of instructions (inlining, a long `main`)
costing what its size says.

## The design

### Data layout

One arena per function, every part of it an array indexed by a number:

* `InstId(u32)`: an instruction's place in a walk of the function (each
  instruction before the regions inside it, a region's instructions in
  order), so "before" is a comparison of numbers and a region's
  instructions are a contiguous run in the common case.
* `RegionId(u32)`: 0 the body; each region records its owner instruction,
  which of the owner's regions it is (then, else, done, step) and where it
  starts.
* `Val(u32)`, as now: each value's defining instruction (`def`), its type,
  and its readers, all readers of all values in **one** array, each value's
  run found by an offset (compressed rows): no list per value, no map.
* Operands of variable count (calls, records, packs, joins) in one shared
  pool, an instruction holding a start and a length; trees (`Map`,
  `Reduce`) as nodes in a pool of their own, children by index.
* Side tables, one per fact, `Vec<Fact>` indexed by `Val` (ranges: two
  `i64`; escape state, ownership state, mutability: a few bits) or by
  `InstId`; sets of values as bitsets.
* The syntax pointers (`*const Expr`) become ids into the checked program
  (an `ExprId`), and `Rc<Spec>` an interned id, so a function is `Send`.

### Migration, in slices that each keep the golden suite and the speed gate green

1. **The index, and the engine's pieces** (this pull request). A read-only
   flat view built from today's tree in one walk (`index.rs`: instruction
   and region numbers, defs, readers in compressed rows), `BitSet`,
   `Worklist`, and operands asked without a list made (`Op::each_operand`,
   `Op::reads`, `Op::mentions`, used at every `operands().contains` of
   the IR and the code generator). `escape` moved onto it: a value's
   readers are looked at, not the whole function for each value it flows
   to. Nothing else changes: the same decisions, the same reasons printed
   (with `MIMIC_IR_VERIFY=1`, as the golden suite runs, each answer is
   checked against the old walk). The IR's form does not change.
2. **Every pass reads the index** (done after slice 1). `fold` reads
   definitions and use counts from the index instead of a `HashMap<Val, Op>`
   of every operation cloned; `reuse` keeps, per value, only what it looks
   through (a constant, a `with`'s fields, a record's, an `if`'s two
   results, the list a push grows, a field read) in an array, where it
   cloned every operation, an `if` with its regions whole; the five walks
   counting uses (`fuse`, `join`, `append`, `reuse`, `fold`) are one,
   `index::use_counts`. The scans for a definition (`find(|i| i.dst ==
   v)`, about 40) stay: nearly all look in the region a pass is changing,
   before a place in it, where an index of the function goes stale with
   each change; they move with the storage (slice 4), where a region's
   instructions are a run of numbers.
3. **The framework's core: facts to a fixed point.** One lattice per fact,
   solved together by one worklist over def–use edges (a value's facts
   change → its readers are queued; a loop's variable joins its init and
   its step's result, widened after a few rounds so ranges end):
   * ranges: an interval per number (today's `ir_range` rules, moved out
     of emission; loops by widening instead of `loop_ranges`' patterns);
   * escape: stays / flows to / escapes, per list (slice 1's rules);
   * aliasing: which values may be the same list or record (a union–find
     over moves, fields, `with`, a loop's state; today implicit in `reuse`
     and `own`);
   * mutability: changed in place / only read, per list and record;
   * ownership: owned / borrowed / handed over at each use (`own`'s rules,
     as facts rather than rewrites; the rewrite then reads them).
   The code generator reads the tables (`ir_ranges` and the like become
   lookups), and `copies` and `MIMIC_IR=why` print from them.
   In reviewable parts:
   * **3a** (built): the engine (`facts.rs`: a fact per value, a worklist
     of instructions revisited when an operand's fact changes, a loop's
     state widened after 8 rounds) and the first lattice, ranges, for
     constants, operators (the code generator's `range::binary`, moved
     here and shared), negation, an `if`'s value, a loop's state, value and
     index. The code generator meets them with its own ranges as it emits
     (`MIMIC_IR_FACTS=0` leaves them out), so nothing it knew is lost.
   * **3b**: the leaves the code generator knows whatever the path (what
     a call gives, `call_range`; the numbers of a list a parameter, a
     field, a call or a literal is, elems.rs) asked by the engine through
     `facts::Leaves`; a tuple's parts read where it is made; and the tests
     of `if`s: a number read in a branch is narrowed by the comparisons
     deciding it (`if i < n { … }`: `i` below `n`'s largest value there).
   * **3b'**: tuples as loop states, a loop's `done` test bounding its
     state in the step; then `ir_range`'s pass and `loop_ranges`' patterns
     go, the tables being the engine's.
   * **3c**: escape as a lattice over the same engine (slice 1's rules).
   * **3d**: aliasing (a union–find) and mutability; **3e**: ownership as
     facts, `own`'s rewrite reading them.
4. **The storage itself flat.** `Function` holds the arenas; `Region`
   becomes a handle; the tree API stays as accessors over the arena while
   its users move, one module at a time (the passes first, then `ir.rs`).
   Cloning a function (the code generator's `strip` of `main`, retries of
   lowering) becomes a copy of a few vectors. Here the IR's form changes:
   a cache of IR across builds (prelude and standard modules) keys on it,
   and must be told.
5. **Passes in parallel.** The questions lowering asks the code generator
   (`Hints`: purity, what a call lends, records in registers, cycles of
   the call graph, the specialisations and what they take over, whether the
   old path fuses an expression) are program facts: computed before
   emission into tables shared read-only. Two depend on other functions'
   IR: `ret_block` (the block a callee's result may be made in, from the
   callee's `escape`) and `lends`; they are answered by running the passes
   in two waves (every function to `own`, then `escape` with the callees'
   answers), each wave parallel. Then every specialisation is lowered and its
   passes run with `mimic_syntax::par::map_mut` over the list of
   specialisations (results in their order, so the output is the same on
   any number of threads), and emission reads the finished functions in
   order. Lowering and the IR's passes leave the single thread of LLVM
   emission: in a debug build, where they are a third of the time, that
   is the larger gain.

### The worklist and the lattices

A fact is a lattice value per `Val` (a bottom, a join, a height bound); the
engine keeps one table per fact and a `Worklist` of values whose facts
changed. Visiting a value applies the transfer function of each of its
readers (found in the index's rows) and, where a reader's own fact grows,
queues it. Facts only grow, so each value is revisited at most height times;
ranges are widened to the type's bounds after a fixed number of rounds at a
loop's variable. Several facts are solved in one run where one feeds another
(a list that does not escape and is not aliased may be changed in place;
an index whose range fits the list's length needs no check). Bitsets hold
the sets the rules ask about (the values flowing from a candidate, the
values a loop defines) and make their unions word at a time.

### What moves first

1. `escape` (slice 1): the clearest fixed point today (its `flows` list is
   a worklist already), and its cost is quadratic.
2. `own`'s last uses and `reuse`/`fold`'s maps (slice 2): the most time of
   the passes after lowering, and pure bookkeeping.
3. Ranges (slice 3): the loop work of 0.4.11 needs them on IR values,
   before emission, in every pass.

## Measured (slice 1)

* The same code: the LLVM IR of ten corpus programs (`deflate`, `huffman`,
  `json`, `fft`, `lz77`, `dct`, `kmeans`, `lzw`, `markdown`, `csv`) is
  identical byte for byte, and `MIMIC_IR=why` prints the same lines in the
  same order. With `MIMIC_IR_VERIFY=1` every answer of `escape` and `own` is
  checked against the old walk: the 10,484-line program builds so, in debug
  and release, and the golden suite runs so in CI.
* The passes, in the 40,000-line program's profile: `join` 151 → 18 samples
  (its quadratic search gone), `own` about 155 → 100; `escape` unchanged
  within the noise (its functions are small: the walk it replaces was
  cheap there). Wall-time samples on a shared machine vary by ±20% between
  runs; the compile-time CI job's instruction counts are the measure.
* A whole build: within the noise of instruction counts (±0.5%), as the
  passes are about 1% of it.

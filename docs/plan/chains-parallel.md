# Chains made parallel: the study (0.4.11)

The study that opens "Chains made parallel" in
[0.4.11](../versions.md#step-0-4-11) (approved by the owner, 2027-01-01):
which programs of the corpus have a loop whose steps depend on each other (a
*chain*), how much of their time it takes, and, for each, whether it is

- **(a)** a recurrence through an associative operation (running sums and
  maxima, linear recurrences as matrix products): a parallel scan or
  reduction;
- **(b)** a two-dimensional dynamic program, each cell reading its left,
  upper and upper-left neighbours: anti-diagonal wavefronts;
- **(c)** a state machine over a long text: each chunk run from every start
  state, the chunks joined;
- **(d)** truly serial.

Then: what each gains on 8 cores against the extra work, the smallest size
where it pays, what the compiler must prove, where in the IR it lives, and
the order to build it in.

## How it was measured

- Every corpus program (`bench/<name>/main.mim`, 137 of them; none of
  `bench/heldout/`) read for loops whose steps depend on each other:
  `evolve`, `settle`, `for`/`while` with `mut` state, and functions calling
  themselves last.
- The 58 programs with such a loop timed on GitHub's Linux runner (speed
  probe, run 53266700479, `dev` at 0a8ee6b0: Xeon Platinum 8573C, 4 logical
  CPUs) on 1, 2 and 4 threads next to C, best of 5; and profiled with perf
  on one thread (20 of them). From the 1- and 4-thread times, the part of
  the one-thread time that does not spread over the cores (the serial part,
  by Amdahl's law: `s = (4·T4/T1 − 1) / 3`).
- `mimic profile` on one thread on the Mac for a few, to place the time in
  the source (see [Local profiles](#local-profiles)).

Every time here is whole-program wall time. The programs are short (most
under 0.2 s on one thread), so the serial part is also where the runtime's
start-up, page faults and the generation of the input go; the perf profiles
separate the chain from these.

## What is parallel already

Before the chains, what the language and compiler already do with no
annotation, since several corpus programs lean on it:

- `trail(f)` and `gather(f)` of `+ × ⌈ ⌊` over numbers are two-pass
  parallel scans and reductions in the runtime (`num_scan`, chunks of 65,536
  elements); of any pure `f`, a parallel tree (`mim_trail`, `mim_gather`).
- A counted loop (`for i in a ‥ b`) whose state only gathers through an
  associative and commutative operator (`s += e(i)`, `⌈`, `⌊`, `& | ^`, `×`)
  is split over the cores, and so is one that also keeps its running values
  in a list (a scan): `mimic_ir::assoc` (`of`, `scan_of`), compiled by
  `mimic_codegen::assoc`. `headers` runs this way: 0.092 s on one thread,
  0.060 s on four.
- Independent calls (`fib(n - 1) + fib(n - 2)`) run as fork-join
  (`mimic_codegen::forkjoin`).
- Several corpus programs were written in the parallel form by hand, which
  is what the compiler would have to find in the plain form: `lcs` (each row
  a map and a `trail(⌈)`), `intervals` (`trail(⌈)` of the ends), `integral`
  (two `trail(+)`), `ini` and `xmltags` (depth as `trail(+)`), `aho` (the
  text cut into 64 chunks, each started `longest − 1` letters early),
  `radix` and `histeq` (counting per chunk or per row, then summed),
  `matchain` (the interval program by diagonals), `bigmul` (carries by
  parallel passes).

What is not covered is the form most chains are written in: an `evolve` or
`settle` over a record (or a function calling itself) whose *counter is a
field of the state* (`s.i + 1`, done when `s.i == n`). `assoc` asks for a
counted loop with the counter as the loop's own index (`Op::Loop { count:
Some(_), index: Some(_), done: None }`); `evolve` and `settle` are lowered
with `index: None`, and a `settle` has a `done` region, so none of the
chains below is looked at today, not even those that are plain sums.

## The programs

Each program with a loop-carried chain in its own code (not inside the
runtime), the chain's share of the one-thread time (from the perf profile,
or the serial part when the profile does not separate it), and its class.
Times: seconds on the Linux runner, C on one thread.

| Program | The chain | C | 1 thr | 4 thr | Serial part | Chain's share (1 thr) | Class |
|---|---|---|---|---|---|---|---|
| `adler32` | `(a + d) % p`, `(b + a) % p` over 8 M bytes (`settle`, counter in the state) | 0.033 | 0.031 | 0.031 | 100% | 89% (`main`) | (a) affine over ℤ/65521 |
| `crc32` | `t[(c ^ d) & 255] ^ c >>> 8` over 8 M bytes | 0.027 | 0.026 | 0.025 | 95% | 88% | (a) linear over GF(2), through a table |
| `crc64` | the same, 64-bit, a function calling itself | 0.028 | 0.026 | 0.026 | 100% | 88% | (a) the same |
| `coins` | `ways[x] = (ways[x] + ways[x − c]) % p`, x from c up, 30 coins × 3 M | 0.134 | 0.143 | 0.143 | 100% | 55% (+35% `copy_i64`, see below) | (a) a running sum at stride c |
| `radix` | `at = pos[d]; pos[d] += 1; out[at] = x`, 4 passes × 8 M | 0.298 | 0.390 | 0.330 | 79% | 58% (`pass`) | (a) a running count per key |
| `varint` | encode: `push` of 1–10 bytes a value; decode: `(z, shift)` over 8 M bytes and `prev +` the delta | 0.070 | 0.083 | 0.077 | 90% | ~50% (`main`) | encode (a) output positions; decode (c) + (a) |
| `huffman` | encode: bit position `pos + l`, words or-ed; decode: a walk down the code tree a bit at a time | 0.004 | 0.009 | 0.012 | 100% | 34% (`main`) | encode (a); decode (c), ~60 states |
| `kmp` | the search automaton over 4 MiB, 8 patterns | 0.115 | 0.114 | 0.103 | 87% | 57% (the searches) | (c), state = matched length ≤ 14 |
| `aho` | the same, one automaton, the text already in 64 chunks by hand | 0.027 | 0.071 | 0.085 | 100% | — | (c), written parallel by hand |
| `http_parse` | a line at a time: in the head or not, the content length, the body cut off the next line | 0.069 | 0.129 | 0.104 | 74% | 22% (`main`) | (c), unbounded state (the length) |
| `wordwrap` | the line so far (0 … 72) over 2 M word lengths, sums of the lines | 0.044 | 0.174 | 0.170 | 97% | ~25% (`main`; building the text is the rest) | (c), 73 states |
| `gridcheck` | an LCG `(x · a + c) >>> 1` threaded through 400,000 grid checks | 0.165 | 0.164 | 0.164 | 100% | a few % (the LCG, inside `tally`'s 19%); the checks the rest | (d) chain, the rest independent: split the loop |
| `bloom` | 7 M `put(f, cell, 1)` | 0.070 | 0.057 | 0.043 | 67% | 53% (`main`) | cells set to one constant: order-free |
| `fenwick` | 1 M updates, each `t[i] += d` up the tree | 0.077 | 0.091 | 0.063 | 59% | ~50% | each cell gathers with `+`: order-free |
| `mapcount` | `m[k] += i % 7 + 1` for 2 M keys | 0.054 | 0.071 | 0.064 | 87% | 75% (the map) | each key gathers with `+`: order-free |
| `lcs` | each row `trail(⌈)` of a map, rows by `evolve` (20,000 × 20,000) | 1.076 | 0.332 | 0.334 | 100% | 100% | (b), rows of 20,001 too short to split |
| `levenshtein` | the row DP, 30–60 letters | 0.142 | 0.147 | 0.051 | 13% | — | (b), tiny; the 20,000 pairs already parallel |
| `dither` | Floyd–Steinberg: reads left, up-left, up, up-right | 0.187 | 0.225 | 0.086 | 18% | — | (b) skewed; the 24 frames already parallel |
| `knapsack` | rows by `evolve`, each row a map over the previous one | 0.095 | 0.064 | 0.093 | 100% | — | no chain in a row; rows serial (d) |
| `catalan`, `partitions` | each number from all those before | 0.203, 0.072 | 0.162, 0.074 | 0.191, 0.076 | 100% | 98% | (d); the inner sums are reductions |
| `bwt`, `huffman` (`check`) | `(s · 31 + x) % p` over 8 K and 18 K | | | | | < 1% | (a) affine, too short to pay |
| `xmltags` | a random walk with a stack of open tags | 0.061 | 0.196 | 0.128 | 54% | small | (d) |
| `fnv1a`, `murmur3`, `xxhash32`, `xxhash64` | hash rounds over 8 MiB | 0.006–0.016 | | | 81–100% | ~90% | (d): made not to regroup |
| `md5`, `sha1`, `sha256` | block after block (Merkle–Damgård) | 0.010–0.029 | | | 95–100% | ~95% | (d) |
| `shuffle`, `langton`, `lis`, `zalgo`, `manacher`, `bigfact`, `totient` | Fisher–Yates; the ant; patience tails; Z and Manacher windows; carries; the sieve's test of `phi[p]` | | | | 78–100% | most | (d) |
| `lz77`, `lzw`, `qoi`, `hull`, `brainf`, `vm`, `nbody`, `heap`, `lru`, `hashmap`, `mst`, `components`, `trie`, `bfs`, `flood`, `maze`, `paths`, `topo` | a dictionary, a window, an interpreter, a stack, a queue, a heap, union-find, a trie | | | | 52–100% | most | (d) |

Programs whose chain is short and inside an outer map that is already
parallel (`polyeval`, `fibmod`, `randwalk`, `collatz`, `mandelbrot`,
`millerrabin`, `pip`, `roman`, `tokenize`, `utf8`, `regex`, `expr`, `lisp`,
`siphash`, `chacha20`, `bitset`, `segments`, `diff`, `sudoku`, `sieve`'s
segments, `bellman`'s relaxations) gain nothing from these techniques: their
cores are busy already. Programs whose outer loop is serial but whose every
step is a parallel map (`life`, `heat`, `rule110`, `traffic`, `ising`,
`sandpile`, `floyd`, `tsp`, `gauss`, `kmeans`, `pagerank`, `fft_map`,
`backprop`) have a chain of generations that is (d), with the parallel work
inside it.

### Findings beside the chains

Three things the measurements showed that are not chains:

- **`coins` copies its 3-million-entry list once per coin**: `copy_i64` is
  35% of its one-thread time (`W { c: c, x: c, ways: s.ways }` while `s`
  still holds the list; each coin's first `put` copies 24 MB). Fixing the
  copy is worth more on one core than any parallel work on it.
- **A crash on `dev`**: `coins` with its step's last line written as a new
  record (`K { k: s.k + 1, ways: w.ways }`) instead of `{ s with … }`
  stops with "a value was retained after it was freed" in a debug build
  and an abort in a release build; 0.4.6 runs it. The smallest program
  that shows it:

  ```
  type W = { c: i64, x: i64, ways: [i64] }
  fn add(w: W) -> W {
      { w with x: w.x + 1, ways: put(w.ways, w.x, w.ways[w.x] + w.ways[w.x - w.c]) }
  }
  type K = { k: i64, ways: [i64] }
  fn coin(s: K) -> K {
      let w = W { c: s.k + 1, x: s.k + 1, ways: s.ways } ▷ evolve(≢ s.ways - s.k - 1, add)
      K { k: s.k + 1, ways: w.ways }
  }
  fn main() {
      let s = K { k: 0, ways: ⍳ 31 } ▷ evolve(2, coin)
      print(s.ways[30])    // 2600
  }
  ```
- **Short maps of heavy elements do not spread**: `aho`'s 64 chunks (each a
  `settle` over 64 KiB) run 0.071 s on one thread and 0.085 s on four,
  `kmp`'s 8 searches 0.114 → 0.103 s; `knapsack` (a map of 100,001 cheap
  cells per row, 2,000 rows) 0.064 → 0.093 s and `catalan` 0.162 → 0.191 s
  get slower with more threads. The first two are maps too short for the
  runtime's grain although each element is long; the last two pay a
  fork and join per row for little work each. The chunked state machine of
  (c) would run into the same first problem: chunks must be handed out one
  each, whatever their number.

## (a) Recurrences through an associative operation

A loop whose state `s` changes as `s' = f(s, x_i)` where the functions
`f(·, x)` compose into something as small as `s`: a sum, a maximum, an
affine map `s' = a·s + b`, a linear map (a matrix), all over one ring. Each
chunk computes its own composed function (its *summary*), the summaries are
combined in order, and — for a scan, when every running value is needed —
each chunk is run again from its true start.

What the corpus has:

| Kind | Programs | Summary of a chunk | Combine | Work on all cores against one | Gain of the chain, 8 cores |
|---|---|---|---|---|---|
| Sum, max, … (only the last value) | `headers` (built), `pagerank`'s total, `partitions`' terms | the chunk's sum | the operator | 1× | ~6–8× |
| Affine in the state over ℤ/m, last value only | `adler32`; `bwt`, `huffman` `check` (too short) | `(Σ d, Σ (L − i)·d, L)` for adler32; `(a^L, b_L)` for `s·a + x` | affine composition, O(1) | ~1.1× | ~6× (`adler32`'s 8 MB of bytes fit the caches of a large machine) |
| Linear over GF(2) through a table | `crc32`, `crc64`, `hash::crc32` (in `deflate`) | the chunk's CRC from 0 | shift by the next chunk's length (a 32×32 or 64×64 bit matrix, log L squarings, zlib's `crc32_combine`) | ~1× | ~5–6× |
| Running sum at a fixed stride, every value kept | `coins` (stride c, mod p) | c running sums | add | 2× (two passes) | ~3–4× |
| Running count per key, every value used | `radix`'s placing | a histogram of the chunk (the program already makes it) | add the chunks before, per key | ~1.1× | ~4× (a scatter, memory-bound) |
| Output position, every value used | `varint` encode, `huffman` encode (`pos + l`) | the chunk's bytes or bits | add | 2× (sizes, then writes) | ~4× |

**Gain and its minimum.** A reduction (last value only) does the serial work
once, split, plus one summary per chunk: it gains close to the cores when
the step is computation and the input is in cache, and is held to the
memory's bandwidth otherwise (the corpus's inputs are mostly lists proven
to hold bytes, 8 MB or so). A scan does two passes, so at
most half the cores; the runtime's `num_scan` measures this on `prefix_sum`:
0.154 s on one thread, 0.116 s on four (a scan of 100 M numbers is
memory-bound). The smallest size that pays is where a chunk's work passes
the cost of handing it out: the runtime's pool takes some microseconds a
fork, a step a nanosecond or two, so about 64 K steps — the chunk the
runtime already uses for `trail` (`SCAN_CHUNK`, 65,536). Below that, one
thread. Every program in the table is over it except `huffman` and the two
`check` loops.

**What the compiler must prove.**

1. *The counter.* The state has a field that starts at a value known on
   entry, grows by a constant each step, and either is compared with a bound
   in `done` (`settle`) or counts as many steps as `evolve` runs; nothing
   else writes it. Then the loop is a counted loop with that field as its
   index, and `assoc` applies. This one step covers every chain of the
   corpus, since every one is written this way (`s.0 + 1`, `{ s with i: s.i
   + 1 }`, a function calling itself with `i + 1`).
2. *The operation.* For each part of the state in the chain: the expression
   that makes it from the state is of a known algebraic kind —
   - a binary operator already gathered by `assoc`;
   - affine in the state: `(a·s + e) % m` with `a` and `m` the same every
     step, `e` read from the step's own input, and the values' ranges
     proving nothing wraps before the `%` (`s < m`, `e ≥ 0`, `a·s + e` under
     2^63). This needs the value ranges of the new analysis framework:
     `adler32`'s `(s.1 + data[s.0]) % 65521` regroups only because every
     `data[i]` is 0 … 255 and `s.1` under 65,521;
   - several parts affine in each other (`adler32`'s `b + a`): a small
     matrix, the parts ordered so that each reads only those before it
     (a triangular matrix, whose composition stays as small as the state);
   - linear over GF(2) (`^`, shifts, `&` by a constant, and a table read at
     a linear function of the state): only when the table is linear, which
     is a fact about its contents. It can be checked when running (each of
     the 256 entries the `^` of the entries of its single bits), a loop
     version chosen on entry. This is narrow (CRCs); `hash::crc32` in the
     runtime can do it by hand first.
3. *Nothing else.* The step has no effect and reads the state only through
   the chain's expressions (`assoc`'s `only_chains`). For an array written
   at the counter's place (`coins`' `put(ways, x, …)` reading `ways[x −
   c]`), the distance between the read and the write is the same every step
   and the write happens once a step: the dependence has one distance `c`,
   so it is `c` interleaved running sums. This is the aliasing part of the
   framework (distance vectors of index expressions in the counter).
4. *For `radix`.* The running count per key decides where each key is
   written; the keys of the chunks may be placed in parallel only if no two
   steps write one place. That holds when the starting positions of the keys
   leave each key room for its count, which is checked on entry (256
   comparisons) and a serial copy kept otherwise (loop versioning, also of
   0.4.11).

**Where it lives.** A pass over `Op::Loop` in the flat IR, after the value
ranges are known: first the counter (turning a state field into `index`),
then the classification of the state's parts (an extension of `assoc.rs`:
a part may be affine or linear, not only gathered by one operator); the code
generator's `assoc.rs` already cuts a loop into chunks and combines their
numbers in order, and needs the new combines (affine composition, a shift
of a CRC) and, for scans, its existing second pass.

## (b) Two-dimensional dynamic programs

A table whose cell reads its left, upper and upper-left neighbours. The
cells of one anti-diagonal are independent, so the diagonals run one after
another, each in parallel; cut into tiles of B × B cells, the tiles of one
anti-diagonal of tiles run in parallel and each keeps its rows' order
inside, so its loads stay in order and it can still use vectors along a row
where there is no left dependence.

What the corpus has: only `lcs` is large, and it is written as rows, each
row a map and a `trail(⌈)` (possible because an LCS row never goes down).
That form does 2–3× the work of the plain DP and spreads over the cores only
within a row: the rows are 20,001 cells, under the scan's chunk of 65,536
and too short for the map to split, so `lcs` runs on one core whatever the
threads (0.332 s on one, 0.334 s on four, though already 3× faster than C's
plain loop). `levenshtein`'s tables are 30–60 letters a side (nothing to
split; its 20,000 pairs are parallel already); `dither`'s error diffusion
also reads up-right (a wavefront skewed by two columns a row) but its 24
frames are parallel already; `knapsack` and `floyd` read only the previous
row or step, so a row is a parallel map, not a wavefront. `matchain`'s
interval program is written by diagonals by hand.

**Gain and its minimum.** No extra work: every cell is computed once. On an
n × m table cut into tiles of B, there are `n/B + m/B − 1` tile diagonals;
the first and last `P` are not full, so the gain on P cores is about
`P · (1 − P·B/min(n, m))`. A tile should be at least some tens of
microseconds of work (B ≥ 64 for a cell of a few nanoseconds), so a table
pays from about `min(n, m) ≥ 4·P·B` ≈ 2,000 cells a side on 8 cores. `lcs`
(20,000²) would gain about 6× on 8 cores over its one-core time if written
as the plain DP — and the plain DP is the form a user writes.

**What the compiler must prove.** A loop over rows (`evolve` with the
counter `i`) whose step builds the new row by a loop over `j` (a map, or a
`settle` pushing one cell a step as `levenshtein` does) reading only
`prev[j]`, `prev[j − 1]` (and `prev[j + k]` for a fixed small `k`, skewing
the wavefront), the row being built at `j − 1` (and `j − k`), and input
read at `i` and `j`: distance vectors `(1, 0)`, `(1, 1)`, `(0, 1)`, all
lexicographically positive, no other state. This is the same distance
analysis as (a)'s `coins`, in two dimensions. The rows kept must be known
(only the last row, or all of them as `levenshtein`'s caller uses only the
last value): tiles need the previous row of tiles, a band of B rows.

**Where it lives.** The same pass over nested `Op::Loop`s (a counted loop
whose step is a counted loop), producing a tiled loop nest; this is the
loop interchange and tiling machinery 0.4.11 builds for matrices ("cache
tiling and loop interchange"), with the tiles of a diagonal handed to the
pool.

## (c) State machines over long texts

A loop over a text whose state has a small part that decides the control
(a DFA state: in a quoted field or not, continuation bytes still needed,
the length matched so far) and otherwise only gathers (counts, sums) or
appends output. Each chunk of the text is run from every possible start
state, keeping per start state its end state and its gathered numbers; the
chunks are then joined in order: the true start state of each chunk is the
end state of the chunk before from its true start, and the numbers of that
run are the ones kept.

**Gain and its minimum.** Run naively, a chunk costs `S` times the serial
work for `S` states, so on P cores the gain is `P / S`: nothing for `kmp`
(S ≤ 14 on 8 cores), nothing for `wordwrap` (73 states). Two things make it
pay:

- *Runs that meet.* Real machines forget their start: `kmp`'s state is a
  function of the last `|p| − 1` letters, UTF-8's of the last 3 bytes,
  `varint` decoding restarts at every byte under 128, a lexer at every
  newline, `wordwrap`'s line at its first break. Running the S starts side
  by side and dropping those that reach a state another run is in, a chunk
  costs `S × (letters until they meet) + the chunk once`. For all of these
  the meeting comes within a word or a few bytes, so the work is ~1× and
  the gain ~P. This is still exact: no start state is guessed.
- *States side by side.* For a transition table and S ≤ 16, the S current
  states of a letter are one vector and the next states one shuffle
  (the data-parallel machines of Mytkowicz, Musuvathi and Schulte, ASPLOS
  2014): S runs for about the cost of one. This needs the machine as a
  table, which only the runtime's own scanners have (`lines`, `split`,
  `json::decode`, `csv`-like helpers).

The smallest chunk that pays: the meeting length × S must be small against
the chunk, and the chunk over the pool's cost: 64 KiB of text at least on 8
cores. `kmp` (4 MiB) and `varint` (about 8 MB) are over it; `huffman`'s
decoding (1.6 M bits) at the edge; `utf8`'s documents (≤ 1,200 bytes) and
`tokenize`'s lines far under it (and parallel over their documents and lines
already).

Where the corpus gains from (c):

| Program | Control state | States | Meet after | Gathered / output | Gain of the chain, 8 cores |
|---|---|---|---|---|---|
| `kmp` | letters matched, 0 … `|p|` | ≤ 14 | `|p| − 1` letters | a count | ~6× per pattern (today the 8 patterns give ~1×, above) |
| `varint` decode | bytes still to come of a number (`shift` / 7) | 10 | the next byte < 128 | the value added to `prev` (a running sum, (a)); values pushed (output positions, (a)) | ~3–4× (two passes for the outputs) |
| `huffman` decode | the node of the code tree | ~60 | a few codes | symbols pushed | ~4× if large; today too short |
| `wordwrap` | the length of the line so far | 73 (0 … 72, or the longest word) | the first break of a line | 3 sums and a maximum | ~6× of its chain, a quarter of the program |
| `http_parse` | in the head or not, and the content length | unbounded (the length is a number from the text) | the next request line | 5 counts | only by guessing the start state: speculation, which stays with the research track of 0.5 |

**What the compiler must prove.** The loop reads the text at the counter
(one element, or a few forward) and nothing else of it; the state splits
into a *control* part whose values are few and known — a range of integers
from the value ranges (`kmp`'s `k` is 0 … `|p|`, `varint`'s `shift` 0 … 63
in steps of 7), or a set of constants — and parts that only gather (as in
(a)) or only append to an output list read nowhere else in the loop; the
step has no effect. The state count must be known on entry (a range may
depend on a value known when the loop starts: `wordwrap`'s longest word),
and the cost model decides from it and the meeting length. A part that is a
number read from the text (`http_parse`'s length) makes the state count
unknown: not this technique.

**Where it lives.** The same pass: the control part's range from the value
ranges of the framework (a fixed point over the loop: the set of values the
part takes), the gathering parts from `assoc`; code generation runs the
chunk's step over a small array of states, merging those that meet (a
compare each step until one run is left), then joins in order, as the scan's
second pass does.

## (d) Truly serial

Most chains of the corpus: hashes made not to regroup (`fnv1a`, `murmur3`,
`xxhash32`, `xxhash64`, `md5`, `sha1`, `sha256`), dictionaries built as
they are read (`lz77`, `lzw`, `qoi`), interpreters (`brainf`, `vm`),
simulations of one body or ant (`nbody`, `langton`), and the algorithms
built on a structure changed every step and read the next (heaps, union-find,
queues of BFS, tries, `lis`' tails, Z and Manacher windows, `hull`'s stack,
`shuffle`, `lru`). These stay serial; speculation is the research track
of 0.5.

## Three more kinds the corpus shows

The corpus has chains that are none of (a)–(c) but cheaper to parallelise
than any of them:

- **(e) A cheap chain carrying costly independent work.** `gridcheck`
  threads an LCG through 400,000 grid checks; the LCG is a few percent of
  the time (it is inside `tally`, 19% with the making of each grid), the
  checks the rest, and each check reads only its `x`. Split
  the loop in two: the chain alone first (serial, 800,000 multiplications),
  its values kept, then the rest as a parallel map and a reduction (`good +
  1`). Gain on 8 cores ~`1 / (0.05 + 0.95/8)` ≈ 6×. This needs the chain's
  parts (those in a cycle of the step's dependences) and the rest (those
  only read from the chain) told apart, which is the dependence analysis
  every kind here starts from. When the chain is also affine (an LCG `(x ·
  a + c) % 2^31`, no shift), each chunk can jump to its start by
  composition (a) and the first pass disappears. The held-out programs
  thread such a generator through most of their loops (named from their
  sources, not measured), and no corpus program does (`gridcheck`'s has a
  shift, so it is not affine): a corpus proxy is missing.
- **(f) Cells or keys that gather.** `bloom` sets cells to one constant,
  `fenwick` adds into cells, `mapcount` adds into a map's keys, `histeq` and
  `radix` count into bins (by hand, per row or chunk). Every write is `l[k]
  = l[k] ⊕ e` with `⊕` associative and commutative (or the same constant
  each time), the list read nowhere else in the loop: the steps may run in
  any order. Each chunk gathers into its own copy and the copies are added
  (few cells: `histeq`'s 256 bins), or the cells are shared and written
  with atomic operations (many cells: `fenwick`'s million), or, for a map,
  the keys are split between threads by their hash. `assoc` gathers numbers
  of the state today; this is the same rule for a list's cells. Gain ~3–5×
  for `fenwick`'s and `bloom`'s update loops (random writes, memory-bound).
- **(g) Output appended each step.** `varint`'s encoding pushes 1–10 bytes
  a value, reading none of the output: the loop is `flatten` of a map, and
  the output's positions are a running sum of the lengths (a). The
  held-out generators append a row a step the same way.

## The counter first

Every chain of the corpus is written with its counter in the state. Without
recognising it, none of (a), (b), (c), (e), (f), (g) applies, not even the
plain sums `assoc` handles in `for` loops. It is also the smallest piece:
an induction variable of `Op::Loop`, found from the step and `done` (a field
set to itself plus a constant, compared with a value fixed in the loop).
Functions calling themselves last are already turned into loops (`extra`)
and need the same recognition of their counting parameter.

## Local profiles

(one thread, `mimic profile`, M3 Pro, `dev` at 0a8ee6b0; a shared machine,
so shares only, no times)

- `adler32`: `main::main` 99.1% self (the `settle` over the bytes), the
  map making the input 0.9%; 8.4 MB allocated in 2 values. The chain is
  the program.
- `wordwrap`: `main::main` 95.2% self, of which the runtime's `memset`
  14.6%, `memmove` 7.8%, allocation 7.8%, `repeat` 5.5%: building and
  splitting the 2-million-word text, 62 MB in 4,000,035 values. The perf
  profile on Linux puts the hottest instructions of `main` in the wrapping
  loop (about a quarter of the time); the rest is the text.
- `coins`: `main::main` 97.9% self, of which `copy_i64` 25.3%; 744 MB
  allocated in 36 values — one copy of the 24 MB list for each of the 30
  coins. `mimic check --copies` reports none ("none left in the code the
  IR compiles"): the copy is on the old path.

## Build order

In the order of what each unlocks, each with the corpus programs it speeds
up on all cores (one core is unchanged: none of this moves the speed gate,
which measures one core):

1. **The counter of `evolve`, `settle` and self-calls** (an induction
   variable becoming `Op::Loop`'s `index`), so `assoc`'s existing reductions
   and scans apply to them. Gains: the plain gathers written as `settle`
   (`pagerank`'s total), and every step below.
2. **Dependence parts of a loop's state** (which parts form a cycle, which
   are only read from it) in the analysis framework, and **(e) splitting
   the loop** at them: `gridcheck` (~6× on 8 cores).
3. **(a) affine and triangular-linear recurrences** over ℤ/m, with the value
   ranges proving the `%` regroups: `adler32` (~5×); with the same
   composition, LCGs threaded through loops (e), the held-out pattern.
4. **(f) cells that gather**: `bloom`, `fenwick`, `mapcount`, and the
   hand-written per-chunk counting of `radix` and `histeq` becoming
   unnecessary.
5. **(a) running values at a fixed distance and per key, (g) output
   positions**: `coins`, `radix` (with a check on entry), `varint`'s
   encoding.
6. **(c) state machines with runs that meet**, a state count from the value
   ranges: `kmp`, `varint`'s decoding, `wordwrap`; and the same machinery
   for the runtime's own scanners.
7. **(b) tiled wavefronts**, with 0.4.11's tiling: `lcs` as the plain DP
   (and `levenshtein` or `dither` when their tables are large).

`crc32`/`crc64` (linear through a table) are best done in `hash::crc32` by
hand; `http_parse` needs a guessed start state (speculation, 0.5's research
track). Independent of all of these, and worth more on one core: `coins`'
copy per coin, and the pool handing out short maps of long elements (`aho`,
`kmp`) and long maps of short elements in a row loop (`knapsack`,
`catalan`).

The cost model of 0.4.13 takes from this: the step's cost (instructions of
the step's region), the trip count (known on entry for all of these), the
extra work factor of the kind (1× reduction, 2× scan, `S ×` meet length
for (c), 1× with a fill and drain of `P·B` for (b)), and the chunk size
where the pool's cost is paid (64 K steps, a 64 KiB text chunk, a 64 × 64
tile).

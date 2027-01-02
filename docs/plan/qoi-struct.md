# Brief: `qoi` within 1.5× of C, by its structural cause (0.4.11)

**Goal.** The 0.4.11 done-when item "`qoi` within 1.5× of C" (one core, on
GitHub's Linux, Windows and macOS machines), by a change to the compiler or
runtime that other programs gain from too, not by tuning `qoi`.

**Where it stood (speed probe on `dev`, 2027-01-02, one core).** Linux
1.82× C (Zen 5), Windows 1.55× (Zen 4), macOS 2.33× (M1 VM).

**What the time is (measured).**

- On an M3 Pro (not a VM) `qoi` is 74 M cycles against C's 67 M: the
  encoder's and decoder's steps are close to C's (the decoder is faster),
  so the code of the loops is not the gap.
- Memory is. `qoi` touches 3,400 pages (16 KB, macOS `time -l`) against
  C's 740; on Linux 5,500–6,400 page faults against C's 1,990, and 12 ms
  of its 43 ms in the kernel (C: 5 of 26). C writes one buffer of each
  kind five times; `qoi` makes its decoded pixels (6 MB, grown by `push`)
  and its encoded bytes (1.5 MB, grown by appends) again in each of its
  five rounds, and every page of them is given and zeroed by the system
  again: one round alone has 2,500 faults (C 1,990), each further round
  about 850 more (C none). `perf record -e page-faults`: 72% were first
  touches by the compiled loops writing those lists.
- Once those are kept (below), three quarters of what is left (1,900 of
  2,480 faults) is the encoded output put behind its 14-byte header:
  `concat(concat(header, end.out), trailer)` made a new 1.5 MB block each
  round and copied the bytes into it, though `end.out` is at its last use
  and its block has room.
- Windows already kept two let-go reservations of megabytes for the next
  big list (#571): it was the system where `qoi` was nearest C.

**The changes.**

1. *Big blocks kept on Linux and macOS, as on Windows.* A list grown past
   a megabyte gets address space of its own (reserved sixteen times over,
   256 MB at least, from a 2 MB boundary for Linux's 2 MB pages, starting
   at another 64-byte place of its first 4 KB each so that big lists read
   together do not share cache sets), grows in place there (past it, on
   Linux, the mapping moves whole with `mremap`), and when let go is kept
   (two at most, 64 MB touched or less) for the next big list, whose pages
   are then already given. Runtime only; Windows runs the same code (its
   reservations as before), its system calls behind three small
   functions. The four entry points stay out of line (never inlined), so
   the list code calling them compiles as it did when they were malloc,
   free, malloc_usable_size and realloc (inlined, `expr`, `levenshtein`
   and `csv` ran 0.7–1.4% more instructions).
2. *A join made in the block of a list handed over to it.* A `concat`
   chain the IR makes as one list (`Op::Join`) takes a whole list at its
   last use (`Piece::Own`, own.rs; a record's field taken out of it when
   the record is read no more, as a `concat` onto it already was); the
   runtime then moves that list's elements up in its own block and writes
   the other pieces around them when it is held once and has room, else
   joins as before and lets it go. A join of bytes now also takes whole
   lists of i64 and short lists of numbers (each checked a byte), so a
   header written as numbers in front of bytes is one join. Outside loops
   only (a join made at each step is short, and the code's own join of
   bytes is quicker there).
3. *A kept block used by a join that stays lets the rest go.* The list a
   round's output is built in may have taken the 8 MB block the last
   round's pixels left; made in place there, the output held it, and the
   next pixels had every page given anew (Windows +10%, measured). On
   Linux and macOS the block's pages past the join (from a 2 MB boundary,
   a megabyte or more) become a block of their own, kept for the next big
   list; on Windows, whose reservations go back whole, such a block is not
   used for the join (made apart, as before).

**Measured (speed probe against `dev`, one core, best of ten in turns).**
Linux (Zen 5): `qoi` 0.027 → 0.020 s, 1.33× C; 580 page faults (C 1,990).
macOS (GitHub's M1, noisy): −13% to −37% over three runs, 1.0–1.5× C.
Windows (Zen 4): unchanged, 1.56× C. What is left on Windows and in the
program's own time everywhere (Linux: 20 ms against C's 12) is mostly the
decoder storing each pixel as an i64 (14% of the time on that store; C
stores 32 bits): narrow storage of lists proven below 2^32, a step of its
own.

**Other programs.** (1): any program that makes a big list, drops it and
makes another: `lz77` −35%, `varint` −25%, `huffman` −22%, `rle` −12%,
`radix` −10% on Linux (one core); on macOS `radix` −8%, `rle` −8%,
`varint` −7%; Windows flat (it kept blocks already). (2) is narrow in the corpus: only `qoi`
puts a header in front of a body built in a loop; the pattern is that of
any encoder writing a container (a length or a checksum first).

**Verified by.** Fixtures `run/big_blocks_kept` (lists of i64 and of
bytes, longer and shorter than the block kept, two alive at once) and
`run/join_own_block` (bytes with a header of numbers, i64, the list read
again after the join, the list held elsewhere too); speed probe against
`dev` on Linux, Windows and macOS; the speed gate in CI.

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
   a megabyte gets address space of its own (reserved four times over,
   64 MB at least, on a 2 MB boundary for Linux's 2 MB pages), grows in
   place there, and when let go is kept (two at most, 64 MB touched or
   less) for the next big list, whose pages are then already given.
   Runtime only; Windows runs the same code, its system calls behind three
   small functions.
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

**Other programs.** (1): any program that makes a big list, drops it and
makes another: `lz77` −33%, `varint` −22%, `huffman` −19%, `rle` −11%,
`radix` −9% on Linux (one core). (2) is narrow in the corpus: only `qoi`
puts a header in front of a body built in a loop; the pattern is that of
any encoder writing a container (a length or a checksum first).

**Verified by.** Fixtures `run/big_blocks_kept` (lists of i64 and of
bytes, longer and shorter than the block kept, two alive at once) and
`run/join_own_block` (bytes with a header of numbers, i64, the list read
again after the join, the list held elsewhere too); speed probe against
`dev` on Linux, Windows and macOS; the speed gate in CI.

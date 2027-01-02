# Brief: `qoi` within 1.5× of C, by its structural cause (0.4.11)

**Goal.** The 0.4.11 done-when item "`qoi` within 1.5× of C" (one core, on
GitHub's Linux, Windows and macOS machines), by a change to the compiler or
runtime that other programs making and dropping big lists gain from too,
not by tuning `qoi`.

**Where it stands (speed probe on `dev`, 2027-01-02, one core).** Linux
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
  about 850 more (C none). `perf record -e page-faults`: 72% are first
  touches by the compiled loops writing those lists.
- Windows already keeps two let-go reservations of megabytes for the next
  big list (#571): it is the system where `qoi` is nearest C.

**The change.** The same on Linux and macOS: a list grown past a megabyte
gets address space of its own (reserved four times over, 64 MB at least,
on a 2 MB boundary for Linux's 2 MB pages), grows in place there, and
when let go is kept (two at most, 64 MB touched or less) for the next big
list, whose pages are then already given. Runtime only; Windows' code is
the same code, its system calls behind three small functions.

**Other programs.** Any program that makes a big list, drops it and makes
another (rounds of a codec, a new grid or buffer each step): Windows
measured `radix` −15% and `knapsack` −12% (four threads) from the same
keep. Watched: programs with two big lists read and written together (x86
4 KB aliasing, #270's `lcs`), and the speed gate on all systems.

**Verified by.** Fixture `run/big_blocks_kept` (lists of i64 and of bytes,
longer and shorter than the block kept, two alive at once); speed probe
against `dev` on Linux, Windows and macOS; the speed gate in CI.

Added
- Slices of bytes read in place: `b[lo ‥ hi]` of a `[u8]`, and a `bytes` or `bytes(n)` segment of a bit pattern, bound to a name that is then only measured (`≢ s`) and indexed (`s[i]`), is never made: the Mimic IR reads the list it comes from at an offset, each index checked against the slice's own length. `bench/headers` from 10.9 G to 2.2 G instructions (C 0.83 G).
- A record type as a segment of a binary: `⟪h: Ipv4, rest: bytes⟫` builds or matches its fields in declaration order at their types' widths (`u4` 4 bits, `u16` 16), the record declared in the same file with whole-number or float fields (`run/bits_records`).
- `MIMIC_IR=why` names the first expression a function leaves to the old path.

Changed
- `b[lo ‥ hi]` of a `[u8]` is a `[u8]` when it runs too (it was a list of i64 with the type `[u8]`), copied at once; `concat(⍬[u8], b[1 ‥ 3])` is bytes.
- Binaries are built through the Mimic IR: their fixed bytes stored at once (each checked to be a byte), their pieces joined into one list; a number given to a `let` of another number type (`let b: u8 = x & 255`, `let p: i64 = port`) is converted in the IR instead of by the old path, so the bit patterns' functions stay in the IR.

Gaps
- set gaps | A `bytes` or `bytes(n)` segment of a bit pattern binds a copy | ✅ 0.4.7: read in place when the name is only measured and indexed (`run/bits_views`); what remains is a row of its own (0.4.8)
- set gaps | `concat(⍬[u8], s)` of a slice `s` | ✅ 0.4.7: a slice of bytes is bytes (`__bytes_slice`)
- add gaps | Found by the 0.4.0 corpus | A slice of bytes read in place stops being a view where it goes further: passed to a function (unless inlined), stored in a record or a list, returned, or read other than by `≢` and `[i]` (a loop over it, `+/`): there it is copied (`b[lo ‥ hi]` copies with one memcpy) | none needed: one copy | 0.4.8 (with slices as views across calls; removing the limit takes option A: a data pointer in the list header, so any list can point into another's elements)
- add gaps | Found by the 0.4.0 corpus | `bench/headers` is 2.6× C (one core, Apple M3: 2.18 G instructions, C 0.83 G): parsing 1.8× (bounds checks on each byte read and fields read twice, in the arm's test and its body), building packets whose bytes come from maps (`⍳ n ¨ f` given to `[u8]`, the old path's maps over sized lists) | none | 0.4.7

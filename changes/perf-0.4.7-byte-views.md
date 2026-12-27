Added
- Slices of bytes read in place: `b[lo ‥ hi]` of a `[u8]`, and a `bytes` or `bytes(n)` segment of a bit pattern, bound to a name that is then only measured (`≢ s`) and indexed (`s[i]`), is never made: the Mimic IR reads the list it comes from at an offset, each index checked against the slice's own length. `bench/headers` from 10.9 G to 1.83 G instructions (C 0.83 G).
- A record type as a segment of a binary: `⟪h: Ipv4, rest: bytes⟫` builds or matches its fields in declaration order at their types' widths (`u4` 4 bits, `u16` 16), the record declared in the same file with whole-number or float fields (`run/bits_records`).
- `MIMIC_IR=why` names the first expression a function leaves to the old path.
- Bounds checks proven by a length tested on the path: after `if ≢ d >= 20 { … }` (or `≢ d > n`, `≢ d == n`, either side of an `and`), `d[k]` with `k` known below 20 needs no check of its own, and after `≢ d >= at + 20` with `at` not negative (`at >= 0` tested, or a sum of such), `d[at + 3]` neither. In any program, not only bit patterns.
- A bit pattern's arm whose fallback is small (`_ => -1`, `_ => None`) is matched by nested tests, each field read once (no field read again by the body after the arm's test).

Changed
- `b[lo ‥ hi]` of a `[u8]` is a `[u8]` when it runs too (it was a list of i64 with the type `[u8]`), copied at once; `concat(⍬[u8], b[1 ‥ 3])` is bytes.
- Binaries are built through the Mimic IR: their fixed bytes stored at once (each checked to be a byte), their pieces joined into one list; a number given to a `let` of another number type (`let b: u8 = x & 255`, `let p: i64 = port`) is converted in the IR instead of by the old path, so the bit patterns' functions stay in the IR.

Gaps
- set gaps | A `bytes` or `bytes(n)` segment of a bit pattern binds a copy | ✅ 0.4.7: read in place when the name is only measured and indexed (`run/bits_views`); what remains is a row of its own (0.4.8)
- set gaps | `concat(⍬[u8], s)` of a slice `s` | ✅ 0.4.7: a slice of bytes is bytes (`__bytes_slice`)
- add gaps | Found by the 0.4.0 corpus | A slice of bytes read in place stops being a view where it goes further: passed to a function (unless inlined), stored in a record or a list, returned, or read other than by `≢` and `[i]` (a loop over it, `+/`): there it is copied (`b[lo ‥ hi]` copies with one memcpy) | none needed: one copy | ✅ 0.4.7 for calls and whole reads (#523): a function that only reads its bytes takes a view (`run/bits_views_calls`), and a whole read makes the bytes a list once where it stands; what is stored, returned or written to is the 0.4.8 row "option A"
- add gaps | Found by the 0.4.0 corpus | `bench/headers` is 2.2× C (one core, Apple M3: 1.83 G instructions, C 0.83 G): parsing 1.56× (1.11 G against 0.72 G: each field read a byte at a time, and each packet a list of the list of packets, counted as it is handed over), building 6.2× (0.72 G against 0.12 G: half of it the option and payload bytes made by `⍳ n ¨ f` given to `[u8]`, the old path's maps over sized lists, the other half the binary's bytes stored one by one and joined) | none | 0.4.7

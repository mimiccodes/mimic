Fixed
- Blocks nested deeply inside `if`s (`if c { { let a = …; if … } }`, as a bit pattern's arm is written) no longer take time and memory exponential in their depth when compiled: 12 levels went past 1.5 GB in `mimic check` (the names a function binds were gathered once per enclosing block); `run/deep_blocks` nests 20.

Changed
- Bytes read one after another and joined by shifts into a big-endian number (`(d[i] << 8) | d[i + 1]`, four or eight such bytes, a bit pattern's `u16`/`u32`/`u64` field), each read inside a length tested on the path, are one load of 2, 4 or 8 bytes and a byte swap (`run/byte_loads_joined`); a list's kind checked once on a path, not at every read.
- A binary built of bytes written out and byte lists is made at its whole length at once, the bytes stored and the lists copied in, with no list made for each piece; `let b: [u8] = ⍳ n ¨ f` is a map of the Mimic IR writing bytes, each checked, not the old path's numbers converted. `bench/headers` from 1.83 G to 1.18 G instructions (C 0.83 G).

Gaps
- set gaps | `bench/headers` is 2.2× C | 0.4.7: 1.42× C (one core, Apple M3: 1.18 G instructions, C 0.83 G): parsing 1.11× (0.795 G against 0.715 G), building 3.4× (0.39 G against 0.115 G: the option and payload bytes `⍳ n ¨ f` made as lists of their own, each allocated and copied into the packet, where C writes them in place)

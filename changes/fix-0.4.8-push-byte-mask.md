Fixed
- A number masked to a byte pushed onto bytes (`push(data, x & 255)`, `0x0F & v`) keeps the list `[u8]`: it was a list of unknown kind, so a loop growing it ran on the old path's generic `push`, a copy each step; it now grows in place in the Mimic IR (100,000 pushes 30.3 M → 23.1 M instructions, 400,000 78.9 M → 49.4 M). A list of unknown kind bound where `[u8]` (or another type) is declared, `let file: [u8] = flatten(parts)`, is converted there in the Mimic IR as on the old path, its function no longer left to the old path (`tests/fixtures/run/bytes_kinds.mim`).

Gaps
- set gaps | An i64 that is not known to be a byte pushed onto bytes (`push(data, x & 255)`) | ✅ 0.4.8: one masked to a byte (`x & c`, `c` from 0 to 255) keeps the list bytes, grown in place in the Mimic IR (`tests/fixtures/run/bytes_kinds.mim`)
- set gaps | `let file: [u8] = flatten(parts)` of a list of `[u8]` lists | ✅ 0.4.8: the list is converted where `[u8]` is declared and the functions it is handed to get `[u8]`; the bit pattern ending in `rest: bytes` calling itself on `rest` runs (`tests/fixtures/run/bytes_kinds.mim`)

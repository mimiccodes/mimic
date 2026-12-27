Fixed
- A read `d[at + 1]` after a test `≢ d >= at + 2` keeps its bounds check when `at` may be so large that `at + 2` passes the largest number: such a read went past the end of the list unchecked.
- A `bytes(n)` segment whose length, read from the data, would carry the place after it past the largest number no longer matches: the pattern stopped the program on an out-of-bounds index instead of going on to the next arm.
- `let b: u8 = x` stops the program on a value a `u8` cannot hold even when only a later branch reads `b`: the check moved into that branch and was skipped when another one ran.
- The arm after a bit pattern no longer sees the pattern's names: `_ => seven()` after `⟪seven: i64⟫` called the field, not the function `seven`.
- A little-endian segment (`u16le`, `f32le`) that does not start on a byte is an error when checking (E0218): its bytes were written in the wrong places.
- `(a` then `<< 4)` on the next line inside parentheses shifts again, as before binaries could be written `<<…>>`: it was a syntax error.
- The `else` block of a bit `let ⟪…⟫ = d else { … }` must leave (`return`, `break` or `panic(…)`), as the text says (E0504): one that did not let the program use names that had no value.
- A `u63` segment takes every number that is not negative: `⟪5: u63, 1: 1⟫` stopped the program, saying 5 did not fit.
- A record segment computed by a call, `⟪mk(): P⟫`, calls it once instead of once for each field.

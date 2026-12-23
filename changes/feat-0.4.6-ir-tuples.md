Changed
- More functions go through the Mimic IR: a `return` from a loop inside an `if` (or `else if`) or a block, a tuple in registers returned from a loop, and a tuple holding lists or text returned from branches or loops (`MIMIC_IR=why` no longer lists them).
- A `for x in xs` that can `break` or `return` no longer checks each read of `xs` against its length: a search over a list runs as many instructions as on the old path (818 M → 517 M for 200,000 searches over 1,000 numbers).
- Integers given to a sized list of floats longer than 16 (`b: [f64 × 81]`, `let b: [f64 × 40] = ⍳ 40`, `-> [f64 × 20]`) become floats, as they do for 16 or fewer; such a parameter's length is checked as the function starts.

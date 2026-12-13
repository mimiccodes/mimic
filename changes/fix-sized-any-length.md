Changed
- A sized list longer than 16 (`[i64 × 81]`) carries its length in its type, as a shorter one does: a list of another known length (`⍳ 80`, what `¨` makes of a sized list, a function's declared result) bound to one, passed for one or returned as one is an error when checking (E0401), not when running.
- A constant index outside the result of a function declared to return a sized list (`let b = board(1)`, then `b[81]`) is refused when checking (E0217), at any size.
- A lambda's parameter named like a sized list (`rows ¨ (c => c[95])` with a `c: [i64 × 81]` outside) is no longer taken for it: E0217 is not reported there.

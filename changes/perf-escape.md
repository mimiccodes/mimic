Changed
- A list of numbers a function makes (`⍳ 25 ¨ f`, `xs × 2`, a sized list `[i64 × 81]` written as `⍳ 81 ¨ f`) that nothing keeps past the call lives on the function's stack, at any length the compiler knows up to 64 KB: no allocation, no reference count, no free. A list returned, stored in a record, changed, captured or lent to a call that could keep it stays on the heap, as before (escape analysis in the Mimic IR). `nbody`'s 25 pulls a step no longer allocate.
- A small helper giving a list element by element (`nbody`'s `pulls`) is inlined where it is used even when its elements call other functions.
- A sized list longer than 16 bound to a value of that length written out (`let b: [i64 × 81] = ⍳ 81 ¨ f`) is compiled through the Mimic IR, without a check when running.

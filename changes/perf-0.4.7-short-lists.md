Changed
- Short lists of every kind of number live in registers, as lists of `i64`, `f64` and truth values did: `[f32 × 4]`, `[u8 × 4]` (a color), `[i32 × 4]`, `[u16 × 3]` and the other sized whole numbers, each element a register of its own type (a byte an `i8`). Their length is part of their type, so a swizzle of one is its elements moved (`tests/fixtures/llvm/swizzle_moves` now checks `[f32 × 4]` and a color too), an index written as a number is checked when compiling, and a function taking or giving one passes it in registers.
- A `let` declaring a list of bytes, of `f32` or of sized whole numbers (`let c: [u8 × 4] = …`, a color literal, `let w: [f32] = …`) no longer leaves its function to the old code generator (`MIMIC_IR=why`: "a statement it does not cover").

Fixed
- `xs ¨ (x => x div 2)` on a list of `i32` (or another sized whole number) no longer stops a release build with an internal compiler error (invalid LLVM IR in the function's vector version).

Gaps
- add gaps | Found by reviews of compiler changes | A function that takes or gives a single `f32` stays on the old code generator: the Mimic IR has no `f32` scalar (`MIMIC_IR=why`: "parameter `x` is of type `f32`", "it returns a `f32`"; `run/sized_numbers`, `tint` in `run/swizzles`). Found making short lists of every number kind live in registers (0.4.7) | none needed: the old path compiles it | 0.4.8 (every function through the IR)

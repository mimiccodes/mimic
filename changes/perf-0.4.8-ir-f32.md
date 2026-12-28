Changed
- A function taking or giving a single `f32` goes through the Mimic IR: an `f32` is a value of its own there, in a register, its arithmetic rounded to f32 at each step as on the old path, a number written next to one of its type, and one returned where an `f64` is declared widened exactly. `MIMIC_IR_F32=0` turns it off, to compare (`tests/fixtures/run/ir_f32.mim`).

Fixed
- An `f32` given where an `f64` is wanted, as a function's result (`fn wide(x: f32) -> f64 { x + 0.0 }`) or a `let` (`let w: f64 = a`), stopped the compiler with invalid LLVM IR or read 0.0: it is widened exactly.

Gaps
- set gaps | A function that takes or gives a single `f32` stays on the old code generator | ✅ 0.4.8: an `f32` value in the Mimic IR (`tests/fixtures/run/ir_f32.mim`)

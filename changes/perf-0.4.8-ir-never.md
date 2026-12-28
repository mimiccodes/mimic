Changed
- A `panic(…)` (or `os::exit`) given as a branch's value, `if n < 0 { panic("negative") }`, no longer keeps its function on the old code generator (`MIMIC_IR=why`: "an expression of type `never`"): the Mimic IR leaves the call to the old path as giving nothing, and the program stops there as before (`tests/fixtures/fail/panic_branch_ir.mim`).

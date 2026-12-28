Changed
- A function that uses single complex numbers (`c64`, `c128`) goes through the Mimic IR: a complex number is a value of its own there, its two parts in registers, passed, returned and carried by loops; `+ - × ÷`, `==` and `≠` are the old path's arithmetic in registers, negation and the math module's functions left to the old path, embedded; one bound where the other width is declared (`let a: c64 = 0.1j0.2`) converted as the old path does. `MIMIC_IR_COMPLEX=0` turns it off, to compare (`tests/fixtures/run/ir_complex.mim`).

Gaps
- set gaps | Complex numbers (`c64`, `c128`, 0.4.6) through the Mimic IR | 0.4.8 (every function through the IR); ✅ lists of complex numbers held by the IR, and single complex numbers in it (`tests/fixtures/run/ir_complex.mim`). Left: maps over lists of them as IR maps, fused and vectorised (they are the old path's loops, embedded)

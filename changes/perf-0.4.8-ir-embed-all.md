Changed
- A function whose every expression the Mimic IR leaves to the old code generator (a constant list, a text built by interpolation, `print(…)`, `join(⍳ n ¨ f, …)`, `sort(xs)`, a list of texts indexed) now goes through the IR as well, its expressions compiled by the old path where they stand. Only one whose expressions hand a list from one to another stays on the old path whole, which fuses across them (`nbody`'s `step`) or hands the list on at its last use (`csv`'s `main`). On the corpus, `MIMIC_IR=why` names 133 such functions before and 45 after (`tests/fixtures/run/ir_embed_only.mim`). `MIMIC_IR_EMBED_ALL=0` turns it off, to compare.
- Lists of complex numbers (`[c64]`, `[c128]`) are a type the Mimic IR holds, moved and released as any list, their elements read by the old path: a function holding them (`fft`'s `main`: `math::fft`, a product, `math::ifft`) no longer stays on the old path for that, and `fft`'s `main` goes through the IR (`tests/fixtures/run/ir_complex_lists.mim`).

Fixed
- A matrix (`[i64 × 2 × 2]`, made by `⥊`) chosen by an `if` in a function the Mimic IR takes was held once too often and never freed (a debug build's leak check: `power(m, n)` by squaring, `tests/fixtures/run/ir_if_matrix_owned.mim`).

Gaps
- set gaps | Complex numbers (`c64`, `c128`, 0.4.6) through the Mimic IR | 0.4.8 (every function through the IR); ✅ lists of complex numbers held by the IR, so no corpus function stays on the old path for them (`tests/fixtures/run/ir_complex_lists.mim`). Left: a single complex number as an IR value (in registers as two floats), and maps over complex lists fused and vectorised by the IR

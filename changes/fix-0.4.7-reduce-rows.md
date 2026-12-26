Fixed
- A list of rows of numbers or truth values written out (`[[1 2] [3 4]]`, `[[bool]]`) works row by row, as a matrix made by `⥊` does: arithmetic with a number or another such list, a comparison with one number, and `+/ ×/ ⌈/ ⌊/ ∧/ ∨/` (and `all`, `any`) of each row. `all([[true false] [true true] [false false]])` gave `false`, reading one number, and `∧/` of such a list was an error; it is `[false true false]`.
- A list of texts compared with one text compares each element with it: `["a" "b"] == "a"` is `[true false]`, where the program stopped with "length mismatch in ==".

Gaps
- set gaps | `∧/` of a list of lists of truth values | ✅ 0.4.7: lists of rows written out work row by row as matrices do, in arithmetic, comparisons with a number and every fold (`run/reduce_rows`)

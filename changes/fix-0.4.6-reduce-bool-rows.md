Fixed
- `∧/` (`all`) of a matrix of truth values was wrong: it compared each row's count of trues with the number of rows, not the row's length, so a 3 × 2 matrix gave false for every row (`[[t f] [t t] [t t]] ▷ ∧/` gave `[false false false]`) and a square one was right only by chance. `∧/` and `∨/` (`all`, `any`) now count each row's falses and trues, for any rank, as `+/` sums each row; of numbers they ask whether each is not 0 (`∨/` summed them, so `[1.5 -2.0 0.25] ▷ ∨/` was false).

Gaps
- add gaps | Found by reviews of compiler changes | `∧/` of a matrix of truth values compared each row's trues with the number of rows (false for every row of a 3 × 2 matrix); `∨/` of numbers summed them (false for `[1.5 -2.0 0.25]`) | ✅ found and fixed in 0.4.6: `all` and `any` count each row's falses and trues (`tests/fixtures/run/reduce_folds.mim`: every fold over truth values, integers and floats of rank 1 to 3)

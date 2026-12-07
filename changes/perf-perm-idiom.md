Changed
- `all(sort(xs) == ⍳ n + c)` on a list of integers is checked in one pass, without sorting: whether xs holds c … c + n - 1 once each, which is what its sorted copy equalling the range means. A length that differs stops the program as the comparison does. The held-out `sudokucheck` takes 31% less time.

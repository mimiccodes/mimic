Fixed
- A `let` inside a lambda, a `for` body or a match arm named like a prelude function (`let sort = [5, 6]`, `let words = …`) is the local where it stands. It was read as the function, so `sort[1]` stopped the program with "cannot index a scalar". The function's name used elsewhere in the same function is still the function.

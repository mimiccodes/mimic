Fixed
- An expression goes on to the next line when its line ends with a binary operator (`a > 0 or`, `n +`) or the next line starts with `and`/`or`; both were errors before, so no program that parsed changes meaning (a line starting with `-` is still a statement of its own).
- `(a > y) != (b > y)`: comparisons in parentheses are values, not a chain; only a comparison written right after another one is refused (E0210).
- `xs ↓ -1`, `⌽ -xs`: where an operand starts after a glyph, `-` is its sign (it was read as a subtraction, an error).
- `(t, x) = f(t)` (and `↩`) assigns a tuple's elements to `mut` variables or places in them (`(s.x, xs[i]) = …`, `_` to skip one, nested tuples); it was E0208.
- `b: [i64] ← …`, `(q, r) ← …` and `mut n: f64 ← …` bind as `let` does; they were errors.
- `type V = (i64, i64)` and `type Pair[A, B] = (A, B)` name tuple types, in their module and the modules inside it; they were errors.

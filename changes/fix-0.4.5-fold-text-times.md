Added
- `fold(xs, f, start)`: `f(acc, x)` for each element in order, starting from `start`, the state of any type (`fold(words, (n, w) => n + ≢ w, 0)`); `/` still folds with an operator.
- A text multiplied by a whole number (`"x" * 3`, which multiplied each byte's code and gave `[360]`) is an error when checking (E0401), its help naming `repeat(s, n)` (and `bytes::of_text(s) * n` for the codes).

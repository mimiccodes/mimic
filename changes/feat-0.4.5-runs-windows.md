Added
- `⍷` (`occurs`) runs: `pat ⍷ xs` is a mask of where `pat` starts as a run in `xs` (lists and texts), and `⍸ (pat ⍷ xs) ↑ k`, `⍸ (xs ¨ f) ↑ k` and `⍸ (⍳ n ¨ f) ↑ k` find the first `k` matches in rounds split among the cores, stopping after the round that finds them.
- `↕` (`sliding`) runs: `xs ↕ n` is every run of `n` neighbours (a text's are texts), and `xs ↕ n ¨ f` gives `f` each window without making them (a moving sum is one pass).
- `⌺` (`stencil`) runs: `xs ⌺ (k, f)` gives `f` each element's `k` neighbours, and on a list of rows its `k×k` neighbourhood row by row; a read past an edge takes the edge's element. A 3×3 neighbourhood is nine reads kept in registers, so an image filter written with `⌺` and no index runs as fast as one written with indices.
- `keys ⌸ values ▷ +/` (and `⌈/`, `⌊/`, `×/`) is a map from each key to its values reduced, and `keys ⌸ 1 ▷ +/` the count of each key: a table per core, merged in order at the end, with no lists of values made.
- `x ∊ (lo ‥ hi)` and `x ∊ [a b c]` (numbers or characters written in the program) compile to comparisons instead of a search.
- `xs[a ‥ b]` on a list is no longer copied before it is used: read by what follows it (`+/ xs[a ‥ b]`, `xs[a ‥ b] ¨ f`), it is a loop over `xs` itself, five times fewer instructions for a sum of slices. On a text, `s[a ‥ b]` is `slice(s, a, b)` (it stopped the program before).

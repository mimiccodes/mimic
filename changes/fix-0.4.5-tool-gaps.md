Fixed
- `mimic fmt --glyphs` writes the syntax glyphs too: `module` as `§`, `fn` as `ƒ`, `let x = v` as `x ← v` (`let mut x = v` as `mut x ← v`; a `let` with a type, a tuple or an `else` keeps its words), a reassignment's `=` as `↩` (`+=` as `+↩`) and `//` as `⍝`; `mimic fmt` turns all of them back into words. A file mixing the two forms now fails `mimic fmt --check` in either form.
- `mimic fmt` respells the code between backticks in comments with the rest of the file (`` `iota n` `` ↔ `` `⍳ n` ``); code that does not lex is left as written. `mimic doc` and doc tests read `⍝` comments as `//` ones.
- `mimic mod update` writes `mod.mim`'s signatures in the form the project's files use: `ƒ f(x: i64) → i64` in a project written in glyphs (their hashes the same in both forms).

Fixed
- `+/` and `×/` of a sized list computed in the same loop (`+/ (xs + 1)` on a `[u16]`) wrap within the type, as `+/ xs` already did, instead of stopping the program; `⌈/` and `⌊/` of such a `[u64]` compare unsigned.
- A `u8` next to an `i8` is an `i16`, which holds both: `200 > 1` is `true` and `200 + 1` is `201`, not `-55`. A list of bytes next to a sized type is read as `i64`s in the checker too, as when the program runs.
- A `u64` meeting a float (`a * 0.5`, `a > 1.0`, `xs * 0.5` on a `[u64]`) uses its unsigned value, not a negative one.
- Formats show a `u64` unsigned: `"{h:x}"`, `"{h:,}"`, `"{h:.1e}"` no longer print a minus sign above 2^63.
- A color literal is four floats ÷ 255 wherever its value meets a declared `[f32 × 4]` or `[f64 × 4]`: also through `if` and `match`, in `return`, in an assignment to a variable declared so, in `{ s with … }` and in named arguments, where it was 255.0 (and an assignment made the variable bytes).
- `all` or `any` testing rows of bytes or other sized numbers made one at a time (`all((⍳ n ¨ (k => color::rgba(…))) ¨ ok)`) no longer fails to compile on arm64 (invalid LLVM IR).
- A color given as text to a `ui::` function that is not one it reads (`"crimson"`, `"transparent"`, `"var(--accent)"`, `"rgb(…)"`) goes to the page's CSS as it is, as before 0.4.7, instead of being dropped; malformed `"#…"` text no longer stops the program.

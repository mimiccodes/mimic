Added
- Swizzles: `v.x`, `v.zyx`, `c.rgb`, `v.xxyy` pick elements of a list of numbers by `x y z w` or `r g b a` (one to four letters of one set), and `v.xy = w`, `v.zw += d`, `s.pos.xz = q` write them on a `let mut` list. A record's field always wins; a letter past a length the compiler knows, or mixed sets, are errors when checking (E0217, E0403). They are the indices written as numbers: on a short list in registers, the elements themselves, with no instruction and no check. Approved by the owner, 2026-12-26.
- Color literals: `#ff8800` (also `#rgb`, `#rgba`, `#rrggbbaa`) is a `[u8 × 4]` of red, green, blue and alpha; where `[f32 × 4]` or `[f64 × 4]` is declared (a `let`, a constant, a parameter, a record field, a result) it is those bytes ÷ 255. The `color` module makes them while running: `color::hex("ff8800")` and `color::rgba(255, 136, 0)`. Approved by the owner, 2026-12-26.
- Angles: `90deg` is the `f64` in radians, beside the durations (`250ms`).
- `ui` sizes are a `ui::Size` (two numbers, kept in registers: no allocation per element): a number is so many pixels as before, and `ui::em(1.5)`, `ui::percent(50)` and `ui::fill` are new; `ui::column` and `ui::row` take `width` and `height`.
- `tests/fixtures/llvm/`: programs whose optimised LLVM code is checked (`// llvm-moves: f`, built with `MIMIC_LLVM_KEEP`); `swizzle_moves` shows that swizzles compile to register moves.

Changed
- `ui` colors (`color:`, `background:`) are `[u8 × 4]`, written `#888`, instead of text. Text (`"#888"`, `"red"`, a text value) still compiles and works, with a warning (E0401), and becomes an error in 0.4.8.

Gaps
- add gaps | Found by reviews of compiler changes | A `ui` color given as text (`color: "#888"`, `"red"`, a text value) where `[u8 × 4]` is declared compiles with a warning (E0401) and is read as a color when the program runs, since colors became `[u8 × 4]` in 0.4.7 | write a color literal, `#888`, or `color::hex(text)` | a warning in 0.4.7, an error in 0.4.8

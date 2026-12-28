Changed
- Maps over lists of a sized type (`[u16] ¨`, `xs * 3 + 1` on a `[u32]`, `[f32]`, `[i32]`, bytes) are the Mimic IR's own maps, as those over `[i64]` and `[f64]` are: each operation on the type wraps or rounds where the fused loops did (a narrowing step in the IR's tree, `Tree::Narrow`), and a map over a list held once writes over it as theirs do. The same loops as before (they were the old path's, embedded): 50 passes of `xs * 3 + 7` over 1,000,000 `u16`s, 52.7 M → 52.2 M instructions. `MIMIC_IR_SIZED_MAPS=0` leaves them embedded, to compare (`tests/fixtures/run/ir_sized_maps.mim`).

Gaps
- set gaps | Maps over lists of a sized type (`[u16] ¨ f`, `xs * 3` on a `[u32]`) | ✅ 0.4.8: the Mimic IR's own maps, each operation narrowed as on the old path (`tests/fixtures/run/ir_sized_maps.mim`)

Changed
- `div`, `%`, the order (`<` `≤` `>` `≥`), `⌈ ⌊` and `>>` on whole lists of `u64` are computed in the fused loop, unsigned, with the rest of the expression (they were the runtime's, one call per element, since a fused kernel computed signed): five such operations over 2,000,000 numbers, 818 M → 74 M instructions. A u64 above 2⁶³ stays positive in each (`tests/fixtures/run/u64_lists.mim`). Not on the GPU (its kernels compute signed). `MIMIC_U64_KERNELS=0` turns it off, to compare.

Gaps
- set gaps | The `u64` operations that differ from an i64's (`div`, `%`, the order, `⌈ ⌊`, `>>`) on whole lists of `u64` | ✅ 0.4.8: in the fused loop, unsigned (818 M → 74 M instructions on five operations over 2,000,000 numbers; `tests/fixtures/run/u64_lists.mim`)

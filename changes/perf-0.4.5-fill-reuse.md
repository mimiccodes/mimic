Changed
- `x ⥊ [n]` with `x` a number or a truth value fills its list in one pass instead of going through the general reshape: 200 calls making a list of a million this way and writing it, 6.2 G → 0.46 G instructions.
- A `match` arm taking apart a variant of a node its function takes over and building the same variant again (`Bin(a, v, b) if k < v => Bin(add(a, k), v, b)`) writes the new fields into that node in the Mimic IR too, so a guarded tree insert no longer stays on the old code path: 200,000 inserts 3.92 G → 1.03 G instructions.

Changed
- `a ⥊ dims` of a list or array the code holds for the last time (made right there, `⍳ (n × d) ¨ f ⥊ [n d]`, or a variable at its last use), held once and of as many elements as the shape, gives that storage the new shape: nothing is allocated or copied (before, every reshape made a new array and copied the elements). A list still used after is copied, as before. 300 matrices of 100 × 1000 made by `¨` and reshaped: 950 M → 903 M instructions, peak memory 3.6 → 2.5 MB; `backprop` 2,031 M → 2,005 M. `MIMIC_RESHAPE_TAKE=0` turns it off, to compare (`tests/fixtures/run/reshape_take.mim`).

Gaps
- set gaps | `⥊` and `⍉` always copy | 0.4.8 (a reshape or transpose a view over the same storage; one used once reuses its buffer); ✅ a reshape of a list used once reuses its storage (`tests/fixtures/run/reshape_take.mim`); `⍉` read inside `⊠` was already in place. Left: `⍉` alone (a view needs arrays with strides in the runtime)

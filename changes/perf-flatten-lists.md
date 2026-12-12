Changed
- `flatten` of a map giving lists of texts, records or lists is a list of those, typed, so what reads it is compiled for its type; flattening lists of references copies the references in one pass, and appending to a list of references held once grows it in place. A million lists of words flattened: 0.90 s → 0.13 s on one core.
- `flatten(⍳ n ¨ (k => [a, b]))`, pieces of a length known when compiling, makes its list at its whole length and stores each piece in place: `rle` 11% fewer instructions.

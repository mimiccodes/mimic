Changed
- A `let` of a list computed from a variable's length (`let weights = (⍳ (≢ b)) % 255 + 1`), used in one array expression, is fused into that use instead of being made: held-out `caesar` no longer makes an 80 MB list of weights (peak memory 123 MB → 33 MB).

Changed
- `if has(m, k) { … m[k] … }` on a map with `i64`, `f64` or text keys and number or truth-value values looks the key up once: the branch reads the value where the lookup found it (`mapcount` 394 → 359 million instructions).

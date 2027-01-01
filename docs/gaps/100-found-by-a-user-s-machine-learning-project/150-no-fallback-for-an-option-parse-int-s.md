| No fallback for an `Option`: `parse_int(s) ▷ or_else(300)` | ✅ `unwrap_or` for `Option`; for both, `parse_int(s) else { 300 }` | 0.4.3 |

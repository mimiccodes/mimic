| `_` was an ordinary name, bound once per function: `_ ← fs::remove(a)` then `_ ← fs::remove(b)` was E0302 | ✅ `_` binds nothing, any number of times | 0.4.3 |

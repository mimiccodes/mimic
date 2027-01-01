| `let … else` only as its own statement: `parse_int(x) else { 1086 }` inside an expression is E0201 | ✅ `e else { … }` is an expression: the value inside, or what the block gives | 0.4.3 |

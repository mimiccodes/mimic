Changed
- `push(acc, n)` of a whole number onto a list of `i64` handed down a recursion appends the number as it is; it was boxed first, then pushed as a value of any kind (held-out `toposort` 0.24 s → 0.10 s on an M3, `bfsgrid` −20%, `polynomial` −10%).
- `graph::topo` runs in the runtime (Kahn's algorithm in C, same order as before). Its edges are now checked first: lists of different lengths, or an edge to a node outside 0 … n - 1, stop the program with a message naming the edge.

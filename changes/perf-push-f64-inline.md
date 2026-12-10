Changed
- `push(acc, x)` of a float onto a list of f64 held once is a store and a new length when its block has room, written out in place instead of a call to the runtime for each: a generator of ten million floats runs in 60% of the time.

Changed
- A variant without fields (`Leaf`, `None`) is a constant of the program: no load, no first-use making, nothing counted when a node holds it.
- A `match` whose first arm tests the variant reads the tag once for all its arms.
- A number read from a boxed value of exactly its type, and a tuple of numbers read from the heap, are loads in place instead of runtime calls for each field (a lambda over a list of `(bool, i64)` results).

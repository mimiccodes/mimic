Changed
- `xs ⌿ mask` with elements that cannot stop the program (no division, remainder, shift or call) writes every element and moves on only past the kept ones, instead of branching on each: a mask of random data no longer costs a mispredicted branch per element. A hand-written quicksort is 33–50% faster.

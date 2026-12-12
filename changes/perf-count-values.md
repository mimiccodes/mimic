Changed
- `⍳ k ¨ (b => +/ (xs == b))`, how many times each of 0 … k - 1 is in a list of integers, is counted in one pass over the list instead of k passes: `huffman` runs 44% fewer instructions.

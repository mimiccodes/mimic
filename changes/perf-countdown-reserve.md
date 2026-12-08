Changed
- A function counting down to 0 that pushes one number onto its list at each step (`if n == 0 { acc } else { f(n - 1, …, push(acc, …)) }`) makes room for its whole list once instead of doubling it step by step. Generating 10,000,000 floats this way: 43% faster on Linux and 12% on Windows; on macOS, where a growing block moves without copying, it is unchanged.

Changed
- `xs ↑ k` and `xs ↓ k` of a list a function only reads pass the count to the runtime as a plain integer, with no number allocated for it (a merge sort's halves, two per call).

Changed
- A function fetches this thread's heap where it makes or frees a value, not first thing on every call: a recursive insert that reuses its tree's nodes on the way down, and a recursion's base case, no longer pay for it (a search tree's 300,000 inserts and 10,000 range walks: 507 M → 373 M instructions on one core).

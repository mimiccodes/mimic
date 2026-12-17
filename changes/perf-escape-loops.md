Changed
- A list grown by `push` in a counted loop (`evolve(n, …)`, `for i in a ‥ b`) has room for its whole growth made once before the loop: on the function's stack when it stays there, else one heap block of that size.
- Lists of `f64` written out with numbers computed (`[x, x * 2.0]`) and grown by `push` are made whole at once, and live on the stack when they stay in their function, as lists of `i64` do.
- A list made whole and grown in either branch of an `if` is made in each branch, and may live on the stack when what the `if` gives stays in the function.
- A list lent to a function that only reads that parameter lives on the caller's stack whatever the function gives (a list, a record), not only for a pure function giving a number.
- `MIMIC_IR=why` says which lists escape analysis keeps on the stack and why the others stay on the heap.

Changed
- `f(x) + text` appends to the text the call just made, in place, where a new text was made and the call's let go (`repeat("(", k) + body`).
- A list of references or a text shrunk past a pool's edge (a stack popped back to empty) goes back to its own pool when freed, not to a smaller one: a program making many short stacks no longer takes fresh memory for each (28% less memory on a stack-checking test, about 1% fewer instructions).

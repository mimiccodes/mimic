Fixed
- A `settle` or `evolve` over a tuple whose state cannot be kept as its parts is lowered again with every trace of the first attempt taken back (its `let`s read only in array expressions, the loop states it named), not only its instructions and variables.

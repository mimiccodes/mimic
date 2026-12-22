Added
- A pure function of integers and truth values whose range is known when compiling, giving a number or a truth value and doing real work (a loop, a list made, recursion), keeps a table of its results, filled as it is called: 2,000 calls with 4 different arguments run the function 4 times. Safe in parallel maps (no lock); functions with effects are never remembered.

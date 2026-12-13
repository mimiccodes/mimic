Fixed
- A list of lists of numbers released in a function compiled through the IR gives its rows and itself back inline, as elsewhere, not through the runtime a row at a time: a helper inlined by the IR (#395) had made a program checking sudoku grids 9% slower (more on arm64 CI machines). New corpus benchmark `gridcheck`.

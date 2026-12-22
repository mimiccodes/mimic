Added
- `⌺` (stencil) takes a fill value: `xs ⌺ (k, f, fill)` reads `fill` where a read falls past an edge, instead of the edge's element (on a list of rows, every cell of the k×k neighbourhood outside the image), as the shifts' `xs » (n, fill)`. Still one map reading neighbours, the input never copied.
- A fill not of the elements' type is an error when checking (E0401), saying the type it must be.

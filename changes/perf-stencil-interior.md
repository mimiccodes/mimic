Changed
- A map whose function reads its neighbours with the edges tested (a grid cell's eight neighbours, `xs[i - 1]` and `xs[i + 1]`) runs its middle without the tests, vectorised, and only its ends with them: `life` on one core 3.6× faster.

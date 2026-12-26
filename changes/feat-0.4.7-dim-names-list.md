Changed
- A matrix given where a list (`[f64]`) is declared (a record field, a parameter, a `let`, a result) is an error (E0401), as the 0.4.6 warning announced: declare it `[f64 × _ × _]`.

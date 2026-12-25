Changed
- A matrix made by `⥊` given where a list (`[f64]`) is declared, as a record field, a parameter, a `let` or a function's result, gives a warning (E0401): "a list has one dimension, this array 2: declare it `[f64 × _ × _]`; this becomes an error in 0.4.7". It still compiles and runs as before.

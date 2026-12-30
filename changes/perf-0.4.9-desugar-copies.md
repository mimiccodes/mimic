Changed
- Desugaring copies only the functions it may specialise for a function argument (`apply(f, x)`), where it copied every function of the file in each of its rounds. On a generated program of 19,000 lines, reading, parsing and desugaring take 830 M instructions where they took 976 M (410 ms where it took 495 ms, Apple M3 Pro under load).

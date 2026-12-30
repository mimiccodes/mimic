Changed
- Lexing copies nothing: a token's text, a name and a string without escapes point into the source instead of each being copied into a string of its own (twice, as the parser took each token). On a generated program of 19,000 lines, lexing takes 108 M instructions where it took 213 M, and lexing with parsing 303 M where it took 491 M (133 ms where it took 188 ms, Apple M3 Pro under load).

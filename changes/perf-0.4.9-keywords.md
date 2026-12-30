Changed
- The lexer finds a primitive by its word or glyph with a match on the bytes instead of searching the table of 47 primitives for every name it reads, and a primitive's description is read by its number. On a generated program of 19,000 lines, lexing takes 15% fewer instructions (with tokens that copy nothing: 107 M → 91 M, 38 → 33 ms on an Apple M3 Pro under load).

Changed
- `+/ ×/ ⌈/ ⌊/` of a short list kept in registers (a list of a length the program states, such as `let wt = ⍳ 9 ¨ …` then `wt ▷ +/`) is folded in registers, not put on the heap for the runtime's reduction: `filters` 21% fewer instructions, 12% fewer cycles on an M3 Pro (its bilateral pass 54% fewer instructions).

Fixed
- A list read at a running index in a loop no longer stays live through the loop next to its elements' address (#609) when the loop also reads it at a constant index (`s.next[head()]`): those elements are now taken from that address too, so x86 no longer spills the list and reads it back from the stack at each step (`lru` −6.5% instructions on one core, back to 0.4.8).

Gaps
- set gaps | Instructions on one core (valgrind | open, 0.4.10: `lru` fixed (#637, its list no longer live next to its address). Studied, other causes: `pip` loop strength reduction counts its inner index from 1 with the opaque address (11 instructions a step against 9); `bellman` the same live values either way, the register allocator spilling the loop bound at full pressure; `paths`' `rep stosb` counted a byte at a time is valgrind's measure only. Taking lengths from the address too cost `sha1` 3.8% and `tsp` 4.8%

Fixed
- A list read at a running index in a loop no longer stays live through the loop next to its elements' address (#609): its length and its elements at a constant index read in that loop (`≢ xs`, `s.next[head()]`) are now taken from that address too, so x86 no longer spills the list and reads it back from the stack at each step (`lru`'s access loop: 5 fewer spill and reload instructions a step).

Gaps
- set gaps | Instructions on one core (valgrind | open, 0.4.10: `lru` and the lists' lengths fixed (the list no longer live next to its address); the rest not this cause: `pip` loop strength reduction counting its index from 1, `bellman` register choice at full pressure

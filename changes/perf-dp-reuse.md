Changed
- A loop's step lowered in place in the Mimic IR now has its `¨` compiled as an IR map too (it was left to the old path since #395): the numbers the map reads keep their ranges, so its index checks are proven or made once before the loop as before (`knapsack` the same speed either way), and the row the step lets go is reused.
- A map whose list dies at it and reads it only at its own index (`xs ¨ (x => …)`, `⍳ (≢ xs) ¨ (i => … xs[i] …)`) writes its result over that list when nothing else holds it: no new list, less memory.

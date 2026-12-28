Changed
- A loop reading a list made before it checks each index with one comparison, against a length worked out once before the loop (the list's length when its kind is the one read, else 0, so a list of another kind still takes the exact check and its error). The kind's comparison, the same at every step, had been made and branched on again at every read (`tests/fixtures/run/loop_list_limits.mim`, `tests/fixtures/fail/loop_list_limits_end.mim`; `qoi` 465 → 447 M instructions on M3, its decoder 34 → 30 M a round).

Gaps
- add gaps | Found by reviews of compiler changes | A loop reading several bytes at fixed offsets from one position (`data[p + 1]`, `data[p + 2]`, `data[p + 3]`, a decoder's) checks each index on its own, one comparison and branch each, where one check of the first and last would cover them all | the first and last offsets checked together, the others with no check of their own | open, 0.4.9

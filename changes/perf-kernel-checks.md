Changed
- A map whose function tests, for each element, things its loop does not change (whether a neighbouring row is inside the grid, whether it holds numbers) makes those tests once before the loop, and runs a copy of the loop without them when they all hold: `life`'s middle rows are vectorised on x86 too.

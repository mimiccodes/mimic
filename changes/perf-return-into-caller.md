Changed
- A list of numbers a function makes and gives back, read by nothing else there, is made in a block of its caller's stack when the caller keeps it in its own function (a version of the function taking that block), instead of on the heap: `sha256`'s message schedule, one per block, no longer allocated.

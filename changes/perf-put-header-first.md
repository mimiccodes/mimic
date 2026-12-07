Changed
- `put` on a list of numbers reads the list's kind and length before its count, so in a loop like insertion sort's `put(xs, j + 1, xs[j])` they are the reads the index already made and are not made again. The held-out `insertionsort` retires 14% fewer instructions.

Changed
- Making and freeing a small value is quicker: the allocator's usual way (a block from this thread's free list, or one given back to it) no longer saves registers or calls anything, the rest moved out of it. Programs that make a text for every word, field or number spent a sixth of their time there on Linux: `csv` −11%, `template` −11%, `xmltags` −8%, `ini` −7% on one core.
- `repeat(s, n)` fills one letter at once and copies longer texts by doubling, not a copy for each piece: `wordwrap` −25% on Linux.
- `string(n)` of a whole number writes its digits straight into the text, two a step, instead of through a buffer grown on the heap: `numparse` 2.9 → 2.0 G instructions.

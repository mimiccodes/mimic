Changed
- A list of numbers whose length is known only when running (`⍳ n ¨ f`), made and kept in its function, has a stack block of 256 elements: a short one lives there (no allocation, count or free), a longer one on the heap as before. A map that can write over a list dying where it is made still does so.

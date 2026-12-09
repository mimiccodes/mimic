Changed
- A text literal is laid out in the program itself, already built: using one (`push(acc, "a")`, `s + ")"`) no longer calls the runtime to fetch it nor counts a reference to it. A list built from literals letter by letter is made in 60% of the time.

Fixed
- A function reading a list made by `chars(s)` and handing it on to two calls that could run side by side (`expand(cs, c, c, 0) + expand(cs, c, c + 1, 0)`) stopped the build with an internal compiler error; the calls run one after the other.

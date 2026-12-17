Changed
- A function holding `let cs = chars(s)` is compiled by the Mimic IR again, the text kept as it is where it is ASCII (a function reading it as a view called in its version over it, expressions reading it made for the text and for the list).
- `cs ¨ (c => …)` on such a variable runs over its bytes, and `cs ↑ k`, `cs ↓ k` make the list of the letters kept only.
- `join(⍳ n ¨ (k => …), sep)` whose body is built of `if`s, interpolations and texts read or called appends each piece in the join's loop, numbers written as digits, with no closure call per element.

Changed
- In a function reading `chars(s)` as a view, a letter `cs[i]` is a place in a table of the 128 ASCII one-letter texts laid out in the program: no call to fetch the runtime's table, and comparing one with a literal (`c == "("`) no longer reads its length.

Changed
- `[]` passed to a parameter declared a list of numbers is a typed empty list (the shared one) rather than a list of unknown type converted at every call: a merge that starts `merge(a, b, 0, 0, [])` saves three runtime calls per merge.

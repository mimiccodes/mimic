Fixed
- `{ s with last: [7, s.i * 2] }`, a new value reading the record `s` used for the last time there, no longer crashes (SIGSEGV) when the new list has another length than the old one (an empty list replaced, say): the new values are computed before the record moves into the result, on every path that compiles `with`.

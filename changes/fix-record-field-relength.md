Fixed
- A record whose list field was made with a list of one length and given a list of another by `{ r with xs: … }` builds and runs: E0905 (LLVM rejected the record's update), a stop with "record: expected a list of 15 integers", or, for a generic field (`type Box[T] = { xs: T }`), the old list read back. A field declared `[i64]` failed the same way.
- `{ r with xs: [7, 8] }` on a record whose list field has a length known only when running (or longer than 16) no longer stops with "record: expected a list of 2 integers".

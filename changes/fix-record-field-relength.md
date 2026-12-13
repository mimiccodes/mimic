Fixed
- A record whose list field was made with a list of one length and given a list of another by `{ r with xs: … }` builds and runs: E0905 (LLVM rejected the record's update), a stop with "record: expected a list of 15 integers", or, for a generic field (`type Box[T] = { xs: T }`), the old list read back. A field declared `[i64]` failed the same way.

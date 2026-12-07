Changed
- `match parse_int(s) { Some(v) => …, None => … }` (base 10, either arm first, `_` allowed) tests and reads the number directly, with no `Some` made only to be taken apart. The held-out `csvsum` retires 23% fewer instructions.

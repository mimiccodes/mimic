Changed
- Numbers appended one after another onto a list a loop keeps in registers (a `push`, a short list, a short list of a length known only when running) check the list's room once for all of them, not once a number (`qoi`: 557 → 519 million instructions on one core).

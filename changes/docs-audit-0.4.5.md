Changed
- `docs/versions.md`: the 0.4.5 audit: every item of the 0.4.5 row and every gaps row naming 0.4.5, each with its status and evidence (pull requests, fixtures, measurements), and the held-out set measured after the 0.4.5 changes.
- `docs/gaps.md`: four rows tagged 0.4.5 that already worked marked ✅ (`f(x).field`, a truth value as a number, a parameter named like a built-in word, `let … else { panic(…) }`), with fixtures `run/bool_as_number`, `run/let_else_panic`, `run/let_named_like_prelude`, `fail/panic_let_else`, `fail/param_named_keep`.
- `docs/versions.md`, `docs/gaps.md`: the rest of slices as views (a slice bound to a variable or passed to a function read in place, writes into a slice) moved from 0.4.5 to 0.4.8, beside the data layout (approved by the owner 2026-12-20).

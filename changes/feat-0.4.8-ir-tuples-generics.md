Changed
- A `match` on a tuple written out (`match (req.method, req.path) { ("GET", "/items/{id: i64}") => …, _ => … }`) goes through the Mimic IR: each part computed once, then each arm's tuple pattern tested part by part (texts by their length and bytes, captures, guards, `|`), no tuple made. A pattern naming the whole tuple stays on the old path (`tests/fixtures/run/match_text_tuple.mim`).
- Instances of generic records whose type arguments are known (`linalg::LU[[[f64]]]`, a program's own `Box[[f64]]`) go through the Mimic IR as plain records do: made, read field by field and changed with `with`, a field of a type parameter of its argument's type. `linalg::lu_solve` and the functions holding the factors leave the old path (`tests/fixtures/run/generic_record_ir.mim`).

Gaps
- set gaps | A `match` on a tuple of texts (`match (m, p) | ✅ 0.4.8: in the Mimic IR, the tuple's parts tested one by one, no tuple made (`tests/fixtures/run/match_text_tuple.mim`)
- set gaps | The Mimic IR does not take instances of generic records | 0.4.8; ✅ instances with known arguments taken as plain records (`tests/fixtures/run/generic_record_ir.mim`). Left: `linalg::lu` itself (its `let parts = __lu(a)` of unknown type) and `ui`'s `Node[Msg]` and `Attr[Msg]` (generic unions of the standard library)

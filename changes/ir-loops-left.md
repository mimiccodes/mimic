Changed
- Loops: `xs[i] = v`, `xs[i] += v`, `put` and `push` on a list of `f64` go through the Mimic IR (they sent the whole function to the old code generator): in place where the list is held once, and a list a loop alone changes made held once when the loop starts, its writes then checked against the loop's count once. 200 passes of `x[i] = x[i] * 0.5 + b[i]` over a million elements: 4.05 G → 0.38 G instructions; a list of `f64` grown by `push` in a loop is no longer copied at every `push`.
- Loops: `while i < n { …; i += 1 }` (`n` a number, a variable, or the length of a list the loop only writes by index) is a counted range as a `for` is: its bounds checks made once, before the loop.
- A `match` with guards (`n if n > 5 => …`) goes through the Mimic IR, as a value, as a statement changing variables, and in a loop it can leave; a guarded arm that builds again the variant it matches (a tree insert) stays on the old path, which reuses the matched node in place.

Fixed
- A NaN prints as `nan` on every system (Linux printed `-nan` for one with its sign bit set), and the infinities as `inf` and `-inf`, in `print`, `"{x}"`, `string`, lists and `format`.

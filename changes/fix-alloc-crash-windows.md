Fixed
- The compiler no longer reads freed memory when a record update's `concat` holds an `if` inside a block of its own (`{ s with out: concat(s.out, concat(if c { [x] } else { [] }, ys)) }` in an `else`): the blocks inside were rewritten after the outer one had moved them. On Windows it sometimes stopped with `memory allocation of … bytes failed`.

Changed
- `⍋` and `⍒` (and `sort_by`, `min_by`, `max_by`) sort long lists (65,536 keys and more) on every core: each thread sorts a stretch, then each round of merges is shared out by output position; the order is the same stable one as before, equal keys in their order.
- `⍒` sorts largest first directly, without turning the list round twice; and lists of floats sort as integers that keep their order, not boxed one by one (unless one is NaN).

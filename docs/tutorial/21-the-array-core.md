---
title: The array core
description: Sorting by grades, finding with where, in and index_of, gathering and scattering, shifting and rotating, number bases and square roots, grouped totals, runs, windows and stencils.
order: 21
---

# The array core

Chapter 3 met the first glyphs: `⍳`, `⌽`, `+/`, `↑`, `⌿`, `¨`. This chapter adds the ones that sort, search, pick and move elements. Like every glyph, each has a word (`grade_up` for `⍋`) and a digraph to type it on an ASCII keyboard (`\+`); `mimic glyphs` lists them all, and `mimic man ⍋` (or `mimic man grade_up`) has a page for each. They read left to right in trains, bind tighter than arithmetic, and run on all cores on large lists, as `¨` does.

## Sorting: grades

`⍋` (`grade_up`) does not sort a list: it gives the indices that would. `⊇` (`select_at`) then picks the elements at those indices:

```mimic run
module main

fn main() {
    let xs = [30 10 20 10 40]
    print(⍋ xs)                  // where the smallest is, then the next…
    print(xs ⊇ ⍋ xs)             // sorted
    print(xs ⊇ ⍒ xs)             // ⍒ grade_down: largest first
}
```

```output
[1 3 2 0 4]
[10 10 20 30 40]
[40 30 20 10 10]
```

Equal elements keep their order (the two `10`s above), so a grade is a *stable* sort. Indices are more useful than a sorted copy: they order one list by another.

```mimic run
module main

fn main() {
    let names = ["eve" "ada" "bob"]
    let ages = [31 36 25]
    print(names ⊇ ⍋ ages)        // the names, youngest first
}
```

```output
["bob" "eve" "ada"]
```

## Finding: where, in, index_of

`⍸` (`where`) turns a list of truth values into the indices where they are true. With a comparison, it answers "at which positions…?" (the comparison in parentheses: a glyph takes the operand right after it, so `⍸ temps > 24` would compare `⍸ temps`):

```mimic run
module main

fn main() {
    let temps = [12 25 31 18 29]
    print(⍸ (temps > 24))        // the hot days
    print(temps[⍸ (temps > 24)]) // and their temperatures
}
```

```output
[1 2 4]
[25 31 29]
```

`∊` (`in`) asks whether a value occurs in a list, for one value or for each of a list. `⊐` (`index_of`) says where: each value's first position, or the list's length when it is not there.

```mimic run
module main

fn main() {
    let primes = [2 3 5 7 11]
    print(7 ∊ primes)
    print([4 5 6] ∊ primes)
    print(primes ⊐ [5 4])
    print(chars("mimic") ¨ (c => c ∊ ["a" "e" "i" "o" "u"]))
}
```

```output
true
[false true false]
[2 5]
[false true false true false]
```

`in` is also the word of `for`: `for x in xs { … }` and `∀ x ∊ xs { … }` are the same loop.

## Gather and scatter

Indexing with a list of indices is `⊇`: `xs[is]` is `xs ⊇ is`, and `xs[a ‥ b]` gives the elements from `a` up to `b`. Assigning through a list of indices writes each value to its place (a *scatter*), or one value to all of them:

```mimic run
module main

fn main() {
    let xs = [10 20 30 40 50]
    print(xs[[4 0]])
    print(xs[1 ‥ 4])
    let mut board = ⍳ 6 ¨ (i => 0)
    board[[1 4]] = [7 9]
    print(board)
    board[⍸ (board == 0)] = ¯1
    print(board)
}
```

```output
[50 10]
[20 30 40]
[0 7 0 0 9 0]
[-1 7 -1 -1 9 -1]
```

`xs[a ‥ b]` is not copied before it is used: read by what follows it (`+/ xs[a ‥ b]`, `xs[a ‥ b] ¨ f`), it is a loop over `xs` itself. Write the bounds in parentheses when they are sums, `xs[i ‥ (i + 3)]`: a glyph takes the operand right after it, so `i ‥ i + 3` is `(i ‥ i) + 3`.

## Shifting and rotating

`»` (`shift_right`) and `«` (`shift_left`) move a list's elements by some places; what comes in at the edge is the zero of its elements (`0`, `0.0`, `false`, `""`), or a value you give as `(n, fill)`. `⊖` (`rotate`) moves them round instead, so nothing is lost:

```mimic run
module main

fn main() {
    let xs = [1 2 3 4 5]
    print(xs » 1)
    print(xs « 2)
    print(xs » (1, 9))
    print(xs ⊖ 1)
    print(xs ⊖ ¯1)
    print(xs - (xs » 1))         // the difference from the one before
}
```

```output
[0 1 2 3 4]
[3 4 5 0 0]
[9 1 2 3 4]
[2 3 4 5 1]
[5 1 2 3 4]
[1 1 1 1 1]
```

Neighbours without indices: `xs - (xs » 1)` is a running difference, and `xs + (xs « 1) + (xs « 2)` a moving sum of three, each one pass over the list.

## Number bases and square roots

`⊤` (`encode_base`) writes a number as digits in the radices on its left, the last one the least significant; `⊥` (`decode_base`) makes the number back from its digits, in one base or in several:

```mimic run
module main

fn main() {
    print([24 60 60] ⊤ 3661)     // 3661 seconds: 1 hour, 1 minute, 1 second
    print([2 2 2 2] ⊤ 5)         // 5 in four binary digits
    print(2 ⊥ [1 0 1])
    print([24 60 60] ⊥ [1 1 1])
    print(√ 16)
    print(√ [1.0 4.0 9.0])
}
```

```output
[1 1 1]
[0 1 0 1]
5
3661
4.0
[1.0 2.0 3.0]
```

`√` (`sqrt`) is `math::sqrt` as a glyph: an `f64`, elementwise on a list.

## Grouping

`⌸` (`group`) gathers values by key: `keys ⌸ values` is a map from each key to its values, keys in the order they first appear. It is the standard library's `group(keys, values)`:

```mimic run
module main

fn main() {
    let words = ["apple" "bob" "avocado" "cat"]
    let g = (words ¨ (w => slice(w, 0, 1))) ⌸ words
    print(keys(g))
    print(g["a"])
}
```

```output
["a" "b" "c"]
["apple" "avocado"]
```

## Grouped totals

A reduction after `⌸` reduces each key's values instead: `keys ⌸ values ▷ +/` is a map from each key to the sum of its values (`⌈/`, `⌊/` and `×/` work the same), and one value stands for every key, so `keys ⌸ 1 ▷ +/` counts them. No list of values is made: each core keeps a table for its part of the lists, and the tables are merged in order at the end.

```mimic run
module main

fn main() {
    let city = ["oslo" "rome" "oslo" "lima" "rome" "oslo"]
    let rain = [12 3 8 20 5 9]
    let total = city ⌸ rain ▷ +/
    print(keys(total))
    print(total["oslo"])
    print((city ⌸ rain ▷ ⌈/)["rome"])
    print((city ⌸ 1 ▷ +/)["oslo"])
}
```

```output
["oslo" "rome" "lima"]
29
5
3
```

## Runs, windows and neighbourhoods

`⍷` (`occurs`) finds a run: `pat ⍷ xs` is true at each position of `xs` where `pat` starts, and `⍸` turns that into positions. `⍸ … ↑ 1` asks for the first only, and the search stops there: the cores take the list in rounds and none goes far past the first match.

```mimic run
module main

fn main() {
    let xs = [3 1 4 1 5 1 4]
    print([1 4] ⍷ xs)
    print(⍸ ([1 4] ⍷ xs))
    print(⍸ ([1 4] ⍷ xs) ↑ 1)
    print(⍸ ("ss" ⍷ "mississippi"))
    print(⍸ (⍳ 1000000 ¨ (i => i × i > 2000)) ↑ 1)
}
```

```output
[false true false false false true false]
[1 5]
[1]
[2 5]
[45]
```

`↕` (`sliding`) gives every run of `n` neighbours, `xs ↕ n`. Followed by `¨`, the windows are never made: each is read where the function reads it, so a moving sum is one pass.

```mimic run
module main

fn main() {
    let xs = [1 2 3 4 5]
    print(xs ↕ 3)
    print(xs ↕ 3 ¨ (w => +/ w))
    print("abcd" ↕ 2)
}
```

```output
[[1 2 3] [2 3 4] [3 4 5]]
[6 9 12]
["ab" "bc" "cd"]
```

`⌺` (`stencil`) gives a function each element's neighbourhood: `xs ⌺ (3, f)` calls `f` with the element and its neighbour on each side; on a list of rows (an image), with its 3×3 neighbours, row by row. Past an edge, the edge's element is read again. A filter is then written without a single index:

```mimic run
module main

fn main() {
    print([1 5 2 8 3] ⌺ (3, nb => ⌈/ nb))
    let img = [[0 0 0 0] [0 9 9 0] [0 9 9 0] [0 0 0 0]]
    let blur = img ⌺ (3, nb => (+/ nb) div 9)
    print(blur)
    let w = [1 2 1 2 4 2 1 2 1]
    print(img ⌺ (3, nb => (+/ (w × nb)) div 16))
}
```

```output
[5 5 8 8 8]
[[1 2 2 1] [2 4 4 2] [2 4 4 2] [1 2 2 1]]
[[0 1 1 0] [1 5 5 1] [1 5 5 1] [0 1 1 0]]
```

## Characters in a range

`∊` against a range or a list of numbers written in the program compiles to comparisons, not a search (the range in parentheses, as `⍸`'s comparison above): `` c ∊ (`a` ‥ `{`) `` is two (a range stops before its end, so `` `{` ``, the character after `` `z` ``), and `c ∊ [32 9 10]` one per number.

```mimic run
module main

fn main() {
    let codes = chars("Hi, you!") ¨ (c => char_code(c))
    print(codes ¨ (c => c ∊ (`a` ‥ `{`)))
    print(codes ¨ (c => c ∊ [32 33 44]))
}
```

```output
[false true false false true true true false]
[false false true true false false false true]
```

## Still to come

These parse, format and have manual pages, but `mimic check` refuses them (error E0203) until they arrive later in 0.4.5: `⍤` (`at_rank`, a matrix's rows for `¨`), `∘.` (`outer_product`: `xs ∘.× ys`), `∙` (`inner_product`: `a +∙× b`) and `⌹` (`matdiv`, solving and inverting).

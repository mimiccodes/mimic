---
title: The array core
description: Sorting by grades, finding with where, in and index_of, gathering and scattering, shifting and rotating, number bases and square roots, grouped totals, runs, windows and stencils, rows, products and solving.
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

`xs[a ‥ b]` is not copied before it is used: read by what follows it (`+/ xs[a ‥ b]`, `xs[a ‥ b] ¨ f`), it is a loop over `xs` itself. Bound to a name, or passed to a function that only reads it (`search(xs[0 ‥ m], x)`, through any depth of calls, recursion included), it is not copied either: the compiler reads the elements where they are, each index checked against the slice's own length. A slice kept in a record or a list, returned, or changed (`let mut ys = xs[a ‥ b]`) is copied, but only its own elements. The same holds for `xs ↑ n` and `xs ↓ n`: a function calling itself on `xs ↓ 1` reads the one list throughout. Write the bounds in parentheses when they are sums, `xs[i ‥ (i + 3)]`: a glyph takes the operand right after it, so `i ‥ i + 3` is `(i ‥ i) + 3`, an empty slice; the compiler warns where a slice is written so (E0215).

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

To read something else past an edge, give it third, as with the shifts' `(n, fill)`: `xs ⌺ (k, f, fill)`, `fill` of the elements' type. On a list of rows every cell of the neighbourhood outside the image is `fill`:

```mimic run
module main

fn main() {
    print([1 5 2 8 3] ⌺ (3, nb => nb, 0))
    let img = [[1 2 3] [4 5 6] [7 8 9]]
    print(img ⌺ (3, nb => +/ nb, 0))
}
```

```output
[[0 1 5] [1 5 2] [5 2 8] [2 8 3] [8 3 0]]
[[12 21 16] [27 45 33] [24 39 28]]
```

A neighbourhood of any size written in the program works the same way: `img ⌺ (5, nb => (+/ (g × nb)) div 256)` is a 5×5 Gaussian blur with `g` its 25 weights, each pixel's 25 reads summed as they are read. `bench/filters_stencil` is the corpus's five image filters written this way.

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

## Rows: rank

A list of lists is a matrix of rows: `¨` over it visits each row. A matrix made by `⥊` is different: `¨` over it visits its numbers and keeps its shape. `⍤` (`at_rank`) gives a matrix's *cells* of a rank, as a list: `m ⍤ 1` its rows, `m ⍤ 0` its numbers. So `m ⍤ 1 ¨ f` is `f` of each row:

```mimic run
module main

fn main() {
    let m = ⍳ 6 ⥊ [2 3]
    print(m ⍤ 1 ¨ (row => +/ row))     // each row's sum
    print(m ⍤ 1 ¨ (px => px[0]))       // each row's first number
    let rows = [[1 2] [3 4] [5 6]]
    print(rows ⍤ 0)                    // the numbers of a list of lists
}
```

```output
[3 12]
[0 3]
[1 2 3 4 5 6]
```

A negative rank counts down from the matrix's: `m ⍤ ¯1` is its rows whatever its rank.

With `⍉`, cells interleave: an image's three planes, one list each, stacked as a 3-row matrix and turned round, are its pixels, as rows or as one list of numbers:

```mimic run
module main

fn main() {
    let r = [1 2 3]
    let g = [10 20 30]
    let b = [100 200 300]
    let planes = flatten([r g b]) ⥊ [3 (≢ r)]
    print(⍉ planes ⍤ 1 ¨ (px => px[1]))  // each pixel's green
    print(⍉ planes ⍤ 0)                  // r g b r g b …
}
```

```output
[10 20 30]
[1 10 100 2 20 200 3 30 300]
```

## Products: outer and inner

`∘.` (`outer_product`) applies a function to every pair of two lists: `xs ∘.f ys` is a list of rows, one for each of `xs`. The function is an operator, a name or a lambda in parentheses:

```mimic run
module main

fn main() {
    print(⍳ 4 ∘.× ⍳ 4)                         // a multiplication table
    print([1 2 3] ∘.== [3 2 1])                // where they are equal
    print(["a" "b"] ∘.((s, n) => "{s}{n}") [1 2])
}
```

```output
[[0 0 0 0] [0 1 2 3] [0 2 4 6] [0 3 6 9]]
[[false false true] [false true false] [true false false]]
[["a1" "a2"] ["b1" "b2"]]
```

`∙` (`inner_product`) goes between two functions: `a f∙g b` applies `g` to pairs and folds the results with `f`. `+∙×` is the sum of products: the dot product of two vectors, the matrix product of two matrices (lists of rows, or matrices made by `⥊`), and a matrix times a vector. Other functions make other products: `⌊∙+` is a step of shortest paths, the cheapest way through one middle point.

```mimic run
module main

fn main() {
    print([1.0 2.0 3.0] +∙× [4.0 5.0 6.0])     // 4 + 10 + 18
    let a = [[1.0 2.0] [3.0 4.0]]
    let b = [[5.0 6.0] [7.0 8.0]]
    print(a +∙× b)
    print(a +∙× [1.0 1.0])
    let dist = [[0 4 1] [4 0 2] [1 2 0]]
    print(dist ⌊∙+ dist)                       // through one more stop
}
```

```output
32.0
[[19.0 22.0] [43.0 50.0]]
[3.0 7.0]
[[0 3 1] [3 0 2] [1 2 0]]
```

The matrix product of floats goes to the same code as `⊠`: the platform's BLAS where there is one, else Mimic's own kernel on all cores. Shapes that do not fit stop the program, or are an error when checking where the types know the lengths (`[1 2 3] +∙× [4 5]`).

## Solving: matdiv

`⌹` (`matdiv`) solves a system of linear equations: `b ⌹ a` is the `x` for which `a +∙× x` is `b`. Alone, `⌹ a` is the inverse. It works in `f64`, by elimination with partial pivoting, and a singular matrix (no single solution) stops the program with an error:

```mimic run
module main

fn main() {
    // 2x + y = 4, 4y = 8
    let a = [[2.0 1.0] [0.0 4.0]]
    print([4.0 8.0] ⌹ a)
    print(⌹ a)
    print(a +∙× (⌹ a))
}
```

```output
[1.0 2.0]
[[0.5 -0.125] [0.0 0.25]]
[[1.0 0.0] [0.0 1.0]]
```

With a matrix on the left, `b ⌹ a` solves for each of `b`'s columns at once.

## Joining along an axis

`concat` joins two lists. Given two matrices, it puts the second's rows under the first's, and with `axis: 1` it puts them side by side; the other axis must agree. A list of one rank less counts as one row (or, with `axis: 1`, one column). Lists of rows join the same way, row by row:

```mimic run
module main

fn main() {
    let m = ⍳ 4 ⥊ [2 2]
    print(concat(m, [7 8]))          // one more row
    print(concat(m, m, axis: 1))     // side by side
    let a = [[1 2] [3 4]]
    print(concat(a, [[5] [6]], axis: 1))
}
```

```output
[[0 1]
 [2 3]
 [7 8]]
[[0 1 0 1]
 [2 3 2 3]]
[[1 2 5] [3 4 6]]
```

So an image's planes, one list per colour, stack as the rows of a matrix (`concat(concat(r ⥊ [1 n], g ⥊ [1 n]), b)`), and `⍉` of that has one row per pixel, as in the section on rank above.

## Whole values: deep_equal

`==` on two lists compares them element by element and gives a list of truth values, and two lists of different lengths stop the program. To ask whether two values are the same whole value, use `≡` (`deep_equal`, typed `\3`): it gives one truth value, for numbers, texts, lists (lists of lists too), records, tuples, maps and variants alike, comparing all the way down:

```mimic run
module main

type P = { x: i64, name: str }

fn main() {
    print([1 2 3] == [1 2 4])
    print([1 2 3] ≡ [1 2 4])
    print([1 2 3] ≡ [1 2])
    print([[1 2] [3 4]] ≡ [[1 2] [3 4]])
    print(P { x: 1, name: "a" } ≡ P { x: 1, name: "a" })
    print(Some([1 2]) ≡ Some([1 2]))
    let m: [str: i64] = ["a": 1, "b": 2]
    print(m ≡ ["b": 2, "a": 1])
    print(deep_equal("mimic", "mimic"))
}
```

```output
[true true false]
false
false
true
true
true
true
true
```

Numbers compare by value, as with `==` (`2 ≡ 2.0` is true), and a NaN is `≡` to nothing, not even itself. Two values that could never be the same, a list and a text or two different record types, are an error when checking.

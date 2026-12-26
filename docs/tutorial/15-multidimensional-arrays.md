---
title: Arrays in depth
description: Matrices and higher-rank arrays — reshape, transpose, indexing, row reductions and fast matrix products.
order: 15
---

# Arrays in depth

The arrays so far have had one dimension. Mimic arrays can have any number of dimensions: a **matrix** has two, rows and columns.

## Making a matrix

`⥊` (`reshape`) arranges the elements of an array into a new shape:

```mimic run
module main

fn main() {
    let m = ⍳ 6 ⥊ [2 3]
    print(m)
    print(⍴ m)                  // the shape
    print(≢ m)                  // the number of rows
    print([1 0] ⥊ [3 3])        // elements repeat to fill the shape
}
```

```output
[[0 1 2]
 [3 4 5]]
[2 3]
2
[[1 0 1]
 [0 1 0]
 [1 0 1]]
```

## Watch the precedence

Like every two-sided primitive (`↑`, `↓`, `⌿`), `⥊` binds **tighter** than arithmetic, so in `(⍳ 6) * 2 ⥊ [2 3]` it reshapes the `2`. Use parentheses, or the pipe, which binds loosest of all:

```mimic run
module main

fn main() {
    print(((⍳ 6) * 2) ⥊ [2 3])
    print((⍳ 6) * 2 ▷ reshape([2 3]))
}
```

```output
[[0 2 4]
 [6 8 10]]
[[0 2 4]
 [6 8 10]]
```

## Indexing

One index picks a row. One index per dimension picks an element. Assigning works the same way: `board[1, 1] = 5` sets one element, `board[2] = [1 2 3]` a whole row (a number fills it):

```mimic run
module main

fn main() {
    let m = ⍳ 12 ⥊ [3 4]
    print(m[1])
    print(m[1, 2])
    print(m[2][3])

    let mut board = 0 ⥊ [3 3]
    board[1, 1] = 5
    board[0, 2] = 7
    board[2] = [1 2 3]
    print(board)
}
```

```output
[4 5 6 7]
6
11
[[0 0 7]
 [0 5 0]
 [1 2 3]]
```

## Whole-matrix operations

Every operator works elementwise, exactly as on vectors. Reductions work along each **row**:

```mimic run
module main

fn main() {
    let m = ⍳ 6 ⥊ [2 3]
    print(m * 10 + 1)
    print(m > 2)
    print(m ▷ +/)               // row sums
    print(⍉ m)                  // transpose: rows become columns
    print(⍉ m ▷ +/)             // column sums
    print(m ¨ (x => x * x))     // ¨ keeps the shape
    print(⌽ m)                  // reverse the rows
    print(m ↑ 1)                // the first row, still a matrix
}
```

```output
[[1 11 21]
 [31 41 51]]
[[false false false]
 [true true true]]
[3 12]
[[0 3]
 [1 4]
 [2 5]]
[3 5 7]
[[0 1 4]
 [9 16 25]]
[[3 4 5]
 [0 1 2]]
[[0 1 2]]
```

Shapes must match: adding a 2×3 matrix to a 3×2 one stops the program with `shape mismatch: [2 3] vs [3 2]`.

## Matrix product

`⊠` (`matmul`) is the matrix product. A vector on the left acts as a row, a vector on the right as a column, and two vectors give their dot product:

```mimic run
module main

fn main() {
    let a = [1 2 3 4] ⥊ [2 2]
    let b = [5 6 7 8] ⥊ [2 2]
    print(a ⊠ b)
    print([1 1] ⊠ a)            // a row vector times a matrix
    print([1 2 3] ⊠ [4 5 6])    // the dot product
}
```

```output
[[19 22]
 [43 50]]
[4 6]
32
```

`⊠` is built for speed:
* **Floats** go to the platform's BLAS when one is available. On Apple machines that means the Accelerate framework, which uses the chip's matrix units.
* **Otherwise**, and for integers, `⊠` uses Mimic's own cache-blocked kernel on all cores. Multiplying two 1024×1024 float matrices takes about 0.05 seconds on an M3 Pro, either way.
* **A transposed operand is read in place.** `⍉ a ⊠ b`, `a ⊠ ⍉ b` and `⍉ a ⊠ ⍉ b` never make the transposed copy: the kernel and BLAS read the matrix as it is stored. The same holds when the transpose is named first and used once, by the product (`let xt = ⍉ x` then `xt ⊠ dy`), as the backward pass of a layer writes it.

## Example: Fibonacci by matrix power

Raising `[[1 1] [1 0]]` to the *n*-th power gives Fibonacci numbers. Squaring repeatedly takes only about log₂ *n* products:

```mimic run
module main

fn main() {
    let q = [1 1 1 0] ⥊ [2 2]
    print(power(q, 10))
    print(power(q, 90)[0, 1])
}

fn power(m, n: i64) {
    if n == 1 { m }
    else if n % 2 == 0 { let h = power(m, n div 2); h ⊠ h }
    else { m ⊠ power(m, n - 1) }
}
```

```output
[[89 55]
 [55 34]]
2880067194370816120
```

## More dimensions

Nothing is special about two dimensions:

```mimic run
module main

fn main() {
    let cube = ⍳ 24 ⥊ [2 3 4]
    print(cube)
    print(⍴ cube)
    print(cube[1, 2])           // a row of the second block
    print(cube ▷ +/)            // sums along the last axis: a 2×3 matrix
}
```

```output
[[[0 1 2 3]
  [4 5 6 7]
  [8 9 10 11]]

 [[12 13 14 15]
  [16 17 18 19]
  [20 21 22 23]]]
[2 3 4]
[20 21 22 23]
[[6 22 38]
 [54 70 86]]
```

## Matrices in types

A matrix has a type of its own. `[f64 × _ × _]` is a matrix of floats of any size: one `×` per dimension, each a whole number when the size is fixed, or `_` when it is not. A function declares that it takes or gives one like any other type:

```mimic run
module main

fn trace(m: [f64 × _ × _]) -> f64 {
    let mut t = 0.0
    for i in 0 ‥ ≢ m {
        t += m[i, i]
    }
    t
}

fn identity(n: i64) -> [f64 × _ × _] {
    let mut m = 0.0 ⥊ [n n]
    for i in 0 ‥ n {
        m[i, i] = 1.0
    }
    m
}

fn rotate90(m: [i64 × 2 × 2]) -> [i64 × 2 × 2] { ⌽ ⍉ m }

fn main() {
    print(trace(identity(4)))
    print(trace([1 2 3 4] ⥊ [2 2]))   // integers become floats
    print(rotate90([1 2 3 4] ⥊ [2 2]))
}
```

```output
4.0
5.0
[[2 4]
 [1 3]]
```

The compiler knows the type of what `⥊`, `⍉`, `⊠`, `⌹` and `linalg::` make, so such functions compile for matrices, and `m[i, j]` reads the number in place. It refuses what does not fit, before the program runs:

* a vector, `[f64]`, or a matrix of another rank, given for `[f64 × _ × _]`;
* a matrix whose size is written in the type and differs: a 2×3 one given for `[i64 × 2 × 2]`;
* a list of rows, `[[1.0 2.0] [3.0 4.0]]`, which is held differently: make it with `⥊`, or declare the parameter `[[f64]]`;
* `a ⊠ b` where `a`'s columns and `b`'s rows are both known and differ, and an index written as a number outside a known size.

A matrix given where a list, `[f64]`, is declared (a field, a parameter, a `let`, a result) is refused too: declare it `[f64 × _ × _]`.

### Naming the sizes

A function can name a size instead of writing `_`. The same name in two places says the two sizes agree, and in the body the name is the size, a whole number:

```mimic run
module main

fn mul(a: [f64 × n × k], b: [f64 × k × m]) -> [f64 × n × m] { a ⊠ b }

fn trace(m: [f64 × n × n]) -> f64 { +/ (⍳ n ¨ (i => m[i, i])) }

fn dot(a: [f64 × n], b: [f64 × n]) -> f64 { +/ (a × b) }

fn main() {
    let a = [1.0 2.0 3.0 4.0 5.0 6.0] ⥊ [2 3]
    let b = [1.0 0.0 0.0 1.0 1.0 1.0] ⥊ [3 2]
    print(⍴ mul(a, b))
    print(trace(mul(a, b)))
    print(dot([1.0 2.0 3.0], [4.0 5.0 6.0]))
}
```

```output
[2 2]
15.0
32.0
```

`mul(a, a)` is refused before the program runs: `k` would be 3 for `a`'s columns and 2 for its rows. When the sizes are known only as the program runs, they are checked once as the function starts, and a mismatch stops the program with both sizes. The result's names come from the parameters, so `mul` of a 2×3 and a 3×2 matrix is known to be 2×2; a name in the result that no parameter names is an error. Two different names are two sizes that need not agree, so `a ⊠ b` of two `[f64 × n × k]` is refused: `⊠` needs `k` and `n` to be one size.

## Limits for now

* **List functions refuse matrices.** `push`, `concat`, `sort`, `gather` and `trail` work on lists. Flatten a matrix into a vector first with `m ▷ reshape([count])`, where `count` is its number of elements (`⍴ m ▷ ×/`).

Back to the [index](index.md).

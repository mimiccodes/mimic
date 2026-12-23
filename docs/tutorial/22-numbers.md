---
title: Numbers
description: Complex numbers (c128 and c64, written 3j4), their arithmetic and the math module's functions on them, lists of them, and the tensor product ⊗ and the adjoint †.
order: 22
---

# Numbers

Mimic's numbers so far were whole numbers (`i64`, `i32`) and floats (`f64`, `f32`). This chapter adds complex numbers, and two glyphs that come with them in linear algebra: `⊗`, the tensor product, and `†`, the adjoint.

## Complex numbers

A complex number is written with `j` between its real and imaginary parts: `3j4` is 3 + 4i. Each part is written as any number is, `¯` for a negative one: `¯2j0.5` is −2 + 0.5i and `0j¯1` is −i. Printing writes them the same way.

```mimic run
module main

fn main() {
    let z = 3j4
    let w = ¯2j0.5
    print(z + w)
    print(z * w)
    print(z / 0j1)
    print(-z)
    print(2.5 * z)               // a real number is one with no imaginary part
    print(0j1 * 0j1)             // i² is −1
    print(z == 3j4)
    print("z is {z}")
}
```

```output
1j4.5
¯8j¯6.5
4j¯3
¯3j¯4
7.5j10
¯1j0
true
z is 3j4
```

A literal is a `c128`: two `f64`. A `c64` holds two `f32`, rounded after every operation as `f32` arithmetic is; an annotation converts (`let s: c64 = 0.5j1`). Either is a real type: a pair of floats in registers, not a value on the heap.

Complex numbers have no order: `z < w` is an error when checking (E0407), and so are `⌈`, `⌊`, `div` and `%`. Compare their magnitudes or their parts instead.

## The math module

`math::re` and `math::im` give the parts, `math::conj` the conjugate, `math::abs` the magnitude (`∣ z` too) and `math::arg` the angle. `math::exp` and `math::sqrt` take complex numbers as well as real ones, and `math::complex(re, im)` makes one from two floats:

```mimic run
module main

fn main() {
    let z = 3j4
    print(math::re(z))
    print(math::im(z))
    print(math::conj(z))
    print(math::abs(z))
    print(math::arg(0j1))                 // π/2
    print(math::sqrt(¯4j0))               // the root with a real part ≥ 0
    print(math::exp(0j0))
    print(math::complex(1.0, 2.0) * 2)
    print(math::cis(0.0))                 // cos θ + i sin θ
}
```

```output
3.0
4.0
3j¯4
5.0
1.5707963267948966
0j2
1j0
2j4
1j0
```

On real numbers, `math::abs` and `math::conj` keep their meaning (`math::abs(¯2.5)` is `2.5`), and `math::im` is 0.

## Lists of complex numbers

A list of complex numbers stores the pairs one after another, as C's arrays of `double _Complex` do. Arithmetic works element by element, `+/` and `×/` add and multiply them, and `¨`, indexing, `↑`, `↓`, `⌽`, `∘.`, `⍉` and the matrix product take them:

```mimic run
module main

fn main() {
    let zs = [1j1 2j0 0j¯3]
    print(zs * 0j1)
    print(zs ▷ +/)
    print(zs ¨ (z => math::abs(z)))
    print([1 2.5 0j1])                    // a real number among them is complex too
    let m = [[1j1 2j0] [0j1 1j0]]
    print(m +∙× m)
}
```

```output
[¯1j1 0j2 3j0]
3j¯2
[1.4142135623730951 2.0 3.0]
[1j0 2.5j0 0j1]
[[0j4 4j2] [¯1j2 1j2]]
```

## Tensor products: `⊗`

`a ⊗ b` (`kron`, typed `\6`) is the tensor product, also called the Kronecker product. Of two vectors it is every product, the left one's index the slower; of two matrices, each number of the left times the whole of the right, in blocks:

```mimic run
module main

fn main() {
    print([1 2] ⊗ [10 20 30])
    let a = [[1 2] [3 4]]
    let b = [[0 1] [1 0]]
    print(a ⊗ b)
    print(3 ⊗ 4)                          // two numbers: their product
}
```

```output
[10 20 30 20 40 60]
[[0 1 0 2] [1 0 2 0] [0 3 0 4] [3 0 4 0]]
12
```

A 2×2 matrix and a 2×2 matrix give a 4×4 one: in quantum computing, this is how two qubits' operators combine into one on both.

## The adjoint: `†`

`† m` (`adjoint`, typed `\'`) is the conjugate transpose: its rows become its columns, and each complex number its conjugate. For real numbers it is the same as `⍉`. A matrix equal to its adjoint is Hermitian:

```mimic run
module main

fn main() {
    let h = [[1j1 2j¯1] [0j3 4j0]]
    print(† h)
    let herm = [[2j0 1j1] [1j¯1 3j0]]
    print(† herm ≡ herm)
    print(† [[1 2 3] [4 5 6]])
}
```

```output
[[1j¯1 0j¯3] [2j1 4j0]]
true
[[1 4] [2 5] [3 6]]
```

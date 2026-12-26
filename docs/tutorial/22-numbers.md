---
title: Numbers
description: Sized whole numbers (i8 … u64) and bytes, complex numbers (c128 and c64, written 3j4), their arithmetic and the math module's functions on them, lists of them, the tensor product ⊗ and the adjoint †, Fourier transforms, linear algebra and statistics.
order: 22
---

# Numbers

Mimic's numbers so far were whole numbers (`i64`, `i32`) and floats (`f64`, `f32`). This chapter adds whole numbers of every width, signed and unsigned, then complex numbers, and two glyphs that come with them in linear algebra: `⊗`, the tensor product, and `†`, the adjoint.

## Sized whole numbers

`i8`, `i16`, `i32`, `u8`, `u16`, `u32` and `u64` are whole numbers of 8 to 64 bits, signed (`i`) or unsigned (`u`), as C's `int8_t` … `uint64_t`. A value of one is a register of that width, and a list of them stores each element at its width: a `[u16]` of a million numbers takes 2 MB, not 8.

Their arithmetic wraps within the type, as C's unsigned arithmetic does. A number written in the program takes the type it meets, so a hash on 32 bits needs no mask:

```mimic run
module main

// FNV-1a on 32 bits: the multiply wraps at 2^32
fn fnv(h: u32, b: u8) -> u32 { (h ^ b) * 16777619 }

fn main() {
    let a: u16 = 65535
    print(a + 1)                    // wraps: 0
    print(a + 70000)                // 70000 is no u16: an i64
    let big: u64 = 0xFFFF_FFFF_FFFF_FFFF
    print(big)                      // unsigned
    print(big div 2)
    print(big > 1)
    print(fnv(fnv(fnv(2166136261, `a`), `b`), `c`))   // FNV-1a of "abc"
}
```

```output
0
135535
18446744073709551615
9223372036854775807
true
440920331
```

Mixing types widens without losing a value: a `u8` and a `u16` give a `u16`, a `u16` and an `i16` an `i32`, and a sized number next to an `i64` an `i64`. A value goes where a wider type is declared as it is; given where a narrower one is declared it is checked, and one that does not fit stops the program (`a u16 cannot hold 70000`). Mask first to keep the low bits: `let lo: u16 = n & 0xFFFF`. A number written in the program that cannot fit is an error when checking: `let x: u8 = 300` (E0401).

Bytes are `u8`. An element of a `[u8]` reads as an `i64` from 0 to 255, so `b[i] << 24` and `+/ bytes` count past 255, and `fs::read_bytes`' list goes where an `[i64]` is wanted. Arithmetic on a whole `[u8]` gives an `[i64]`; declared `[u8]`, it is computed and stored as bytes in one loop, each one checked:

```mimic run
module main

fn total(xs: [i64]) -> i64 { xs ▷ +/ }

fn main() {
    let px = bytes::from([10 200 30])
    print(total(px))
    let lit: [u8] = px + 40
    print(lit)
}
```

```output
240
[50 240 70]
```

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

## Fourier transforms

`math::fft(xs)` is the discrete Fourier transform of a list of numbers, complex or real, and `math::ifft` its inverse; both give a list of `c128`. Any length works: a power of two goes through an iterative radix-2 transform, any other length through Bluestein's algorithm, and a large list is shared out over the cores. Multiplying two transforms point by point and transforming back multiplies polynomials:

```mimic run
module main

fn main() {
    print(math::fft([1.0 2.0 3.0 4.0]))
    print(math::ifft(math::fft([1.0 2.0 3.0 4.0])))
    // (1 + 2x + 3x²)(4 + 5x): pad both to 4, multiply the transforms
    let p = math::ifft(math::fft([1 2 3 0]) * math::fft([4 5 0 0]))
    print(p ¨ (z => math::to_int(math::round(math::re(z)))))
}
```

```output
[10j0 ¯2j2 ¯2j0 ¯2j¯2]
[1j0 2j0 3j0 4j0]
[4 13 22 15]
```

## Linear algebra: `linalg`

The `linalg` module factors matrices, given as lists of rows or made by `⥊`: `linalg::lu` (with partial pivoting), `linalg::qr` and `linalg::cholesky`; and from LU, `linalg::det`, `linalg::inv` and `linalg::solve`, which `⌹` uses too. A result is a matrix of the same kind as the argument.

```mimic run
module main

fn main() {
    let a = [[2.0 1.0] [1.0 3.0]]
    print(linalg::det(a))
    print(linalg::solve(a, [3.0 5.0]))
    let f = linalg::lu(a)          // f.l ⊠ f.u is a's rows in the order f.p
    print(f.l)
    print(f.u)
    print(f.p)
    print(linalg::cholesky([[4.0 2.0] [2.0 5.0]]))
}
```

```output
5.0
[0.8 1.4]
[[1.0 0.0] [0.5 1.0]]
[[2.0 1.0] [0.0 2.5]]
[0 1]
[[2.0 0.0] [1.0 2.0]]
```

`linalg::lu_solve(f, b)` solves with factors made once, for many right-hand sides. A singular matrix stops `inv` and `solve` with a message.

## Statistics: `stats`

```mimic run
module main

fn main() {
    let xs = [2.0 4.0 4.0 4.0 5.0 5.0 7.0 9.0]
    print(stats::mean(xs))
    print(stats::stdev(xs))                  // of the population; sample: true for a sample
    print(stats::median(xs))
    print(stats::quantile(xs, 0.75))
    print(stats::correlation([1.0 2.0 3.0], [2.0 4.0 6.0]))
    print(stats::histogram(xs, 7).counts)    // 7 bins from 2 to 9
}
```

```output
5.0
2.0
4.5
5.5
1.0
[1 0 3 2 0 1 1]
```

`stats::variance`, `stats::covariance` and `stats::histogram_in` (bins over a range you give) complete the module; the sum, smallest and largest are the glyphs `+/`, `⌊/` and `⌈/`.

---
title: Vocabulary design (stage 0.4)
description: The glyphs, words and digraphs added in 0.4.5 to 0.4.7, what each means, and how each fuses.
---
# Vocabulary design (stage 0.4)

**Status:** the array core's glyphs (0.4.5) parse, format and have manual pages; all of them run (see [syntax.md](../syntax.md#the-array-core-045)). The rest of this page is a draft for review. It is the plan for steps 0.4.5 (the array core), 0.4.6 (numbers) and 0.4.7 (bits, bytes and small vectors) in [versions.md](../versions.md).

## Principles

* **Glyphs for general array operations; modules for domains.** A glyph earns its place when code in every field uses it, as it does `¨` and `⊠`. Graphics, quantum and protocol code get their own modules (`gfx::`, `quantum::`) in stage 0.7, built on these glyphs.
* **Every glyph has a word and a digraph**, as today: glyphs and words mix freely, `mimic fmt` writes either, and `\k` types `⌿`.
* **Every existing glyph, word and digraph stays** with its meaning.
* **Every new primitive fuses and runs in parallel** like `¨`: the compiler understands it, so a chain of them is one loop over the data, split over the cores, with SIMD and (from stage 0.5) on the GPU. That is why they belong in the language and not in a library.
* **Added on the IR** ([ir.md](ir.md)): each primitive is one lowering plus its fusion rules, written once.

## The array core (0.4.5)

Digraphs are case-sensitive. The words and digraphs first proposed here were changed where they clashed with what exists now: the digraphs `\A \D \w \E \F \I \L \O \W \B \V` became keywords' (`as`, `mut`, `with`, `extern`, `for`, `use`, `return`, `while`, `unsafe`, `break`, `trusted`), and a primitive's word is reserved, so a word that programs and the standard library use as a name (`find`, `select`, `rank`, `windows`, `encode`, `decode`, `solve`, `inner`, `grade`) would have stopped them compiling. `in` stays: it is also the word `for` reads (`for x in xs`, `∀ x ∊ xs`). `group` is the standard library's `group(keys, values)`, which `⌸` is. The owner approved these words and digraphs on 2026-12-20.

| Glyph | Word | Digraph | Arity | Meaning | Fuses as |
|---|---|---|---|---|---|
| `⍋` | `grade_up` | `\+` | 1 | the indices that sort a list ascending (stable) | a parallel sort of indices; `xs ⊇ ⍋ xs` is `sort(xs)` |
| `⍒` | `grade_down` | `\-` | 1 | the same, descending | as `⍋` |
| `⍸` | `where` | `\@` | 1 | the indices where a list of truth values is true | the `⌿` machinery: counts per chunk, then a parallel write |
| `∊` | `in` | `\n` | 2 | for each element of the left, whether it occurs in the right | a hash set of the right (or a sorted search), then a map |
| `⍷` | `occurs` | `\h` | 2 | where the left list occurs as a run in the right (a mask) | a map over positions comparing a window |
| `⊐` | `index_of` | `\l` | 2 | for each element of the right, its first position in the left (or the length) | a hash index of the left, then a map |
| `⊇` | `select_at` | `\j` | 2 | `xs ⊇ is`: the elements (rows, cells) of `xs` at the indices `is` | a gather inside the consuming loop |
| `⌸` | `group` | `\G` | 2 | `keys ⌸ values`: the values grouped by key, keys in order of first appearance | a parallel hash grouping |
| `⍤` | `at_rank` | `\J` | 2 | `m ⍤ k`: the cells of rank `k` (rows of a matrix, pixels of an image, matrices of a stack), for `¨` | nested maps; rank polymorphism for every function |
| `∘.` | `outer_product` | `\*` | 3 | `xs ∘.f ys`: `f` of every pair, as a matrix (`∘.×` is the multiplication table) | a 2-D map |
| `∙` | `inner_product` | `\N` | 4 | `a f∙g b`: the inner product (`a +∙× b` is the matrix product; `⌈∙+` is a shortest-path step); approved 2026-11-28 | `+∙×` lowers to `⊠`; others to a blocked map and reduction |
| `↕` | `sliding` | `\8` | 2 | `xs ↕ n`: every run of `n` neighbours, as a view (no copy) | reads at offsets inside the consuming loop |
| `⌺` | `stencil` | `\Z` | 2 | `img ⌺ (3, f)`: `f` of each neighbourhood, edges clamped, or `img ⌺ (3, f, fill)` with `fill` read past them | one map reading neighbours; tiled for the cache |
| `»` `«` | `shift_right`, `shift_left` | `\]` `\[` | 2 | shift by `n`, filling with the elements' zero or a value given (`xs » (n, fill)`); approved 2026-11-28 | reads at an offset, or the fill |
| `⊖` | `rotate` | `\Q` | 2 | rotate (`⌽` stays: reverse) | reads at a rotated index |
| `⊤` | `encode_base` | `\2` | 2 | a number as digits in a base or mixed radix (`[24 60 60] ⊤ 3661`) | a map |
| `⊥` | `decode_base` | `\b` | 2 | digits back to a number (`2 ⊥ bits`) | a reduction |
| `⌹` | `matdiv` | `\4` | 1, 2 | `⌹ m`: the inverse; `b ⌹ m`: the solution of `m x = b` (least squares when not square) | LAPACK where present, else Mimic's blocked kernel |
| `√` | `sqrt` | `\q` | 1 | the square root (the same as `math::sqrt`) | one instruction |
| `≡` | `deep_equal` | `\3` | 2 | `a ≡ b`: whether two values are the same whole value, one truth value (numbers, texts, lists of any depth, records, tuples, variants, maps); NaN is `≡` to nothing; two kinds that could never be equal are an error when checking. Added to 0.4.5 by the owner (2026-12-21), for the gap that `==` on lists is element by element | the runtime's structural comparison, stopping at the first difference |

The word and digraph of `≡` were chosen by the owner on 2026-12-21: `deep_equal` and `\3`. The first proposal, `same` and `\=`, clashed with what exists: `same` is a name in the standard library (a function of the `ui` module), in eight corpus programs and in many tests, and a primitive's word is reserved; `\=` is already the digraph of `↩` (and `+\=` of `+↩`).

Scatter, `xs[is] = vs`, and slices, `xs[a ‥ b]`, are indexing forms with no glyph of their own (the owner agreed, 2026-11-28).

## Numbers (0.4.6)

* **Complex numbers:** element types `c64` (two `f32`) and `c128` (two `f64`); literals `3j4` and `0.5j¯1`, printed the same way; `math::re`, `math::im`, `math::abs`, `math::arg`, `math::conj`, `math::cis`, `math::complex`, and `math::exp` and `math::sqrt` of one. Arithmetic and the array glyphs that do not need an order work on them; a complex number is a pair of floats in registers, flat in lists. SIMD and GPU kernels that handle them as pairs are left for later.

| Glyph | Word | Digraph | Arity | Meaning | Fuses as |
|---|---|---|---|---|---|
| `⊗` | `kron` | `\6` | 2 | the tensor (Kronecker) product of two matrices or vectors | a 4-D map, blocked |
| `†` | `adjoint` | `\'` | 1 | the conjugate transpose (the transpose for real numbers) | `⍉` with a map |

The digraphs of `⊗` and `†` were chosen by the owner on 2026-12-23: `\6` and `\'`. The first proposal, `\K` and `\H`, clashed with what exists: they are the digraphs of `⊨` (`match`) and `⊢` (`test`).

* **Libraries on them:** `math::fft` and `math::ifft` (radix 2, 3, 5 and mixed, in parallel), linear algebra (`math::lu`, `math::qr`, `math::svd`, `math::eig`), statistics (`math::mean`, `math::variance`, `math::median`, `math::percentile`, `math::histogram`).

## Bits, bytes and small vectors (0.4.7)

* **Sized and unsigned integers:** `u16`, `u32`, `u64`, `i16` beside today's `u8`, `i32`, `i64` (wrapping arithmetic, as `i32` today).
* **Bit syntax**, for binary data, in patterns and in construction:

  ```text
  match packet {
      <<version: 4, ihl: 4, _: 8, length: 16, rest: bytes>> => …
  }
  let header = <<1: 8, kind: 8, length: 32 big, payload: bytes>>
  ```

  Sizes in bits; byte order `big` (the default, network order) or `little`; `bytes` for the rest. A match compiles to loads and shifts, with no copies.
* **Packed records:** `type Header = packed { magic: u32, flags: u16, size: u64 }`, with exactly that layout in memory (for files, hardware and C).
* **Byte views:** a part of a `[u8]` without copying (`data[4 ‥ 20]` as a view), for parsers and protocols.
* **Swizzles:** `v.x`, `v.xy`, `c.rgb`, `p.zyx` on lists of numbers (`x y z w`, `r g b a`), read and written (`v.xy = w`). Register moves, no calls. Built in 0.4.7 (owner, 2026-12-26).
* **Literals:** colors `#ff8800` and `#ff880080`, a `[u8 × 4]` (floats ÷ 255 where `[f32 × 4]` or `[f64 × 4]` is declared), and angles `90deg` (radians), beside the durations (`250ms`). Units for layout (`12px`, `50%`, `2em`) were not added (owner, 2026-12-26): sizes are pixel numbers, with `ui::em`, `ui::percent` and `ui::fill`.

## Open questions

1. **The inner product's glyph.** Decided (2026-11-28): `∙`, between two functions (`a +∙× b`).
2. **The outer product's form.** `∘.f` (APL), one glyph followed by a function, as parsed since 0.4.5; `outer_product` in words.
3. **`«` and `»`** are small in some fonts; `⇠` and `⇢` are alternatives. (`«` and `»` were approved, 2026-11-28.)
4. **Ket literals** for quantum code (`|0⟩`, `|ψ⟩`): decided with `quantum::` in stage 0.7.
5. **Tacit trains** (`(+/ ÷ ≢)` as an average) and user-defined operators: powerful, but more to learn; proposed for the language-completion stage (0.12).
6. **Which of these also get net rules** (for pure recursive code on interaction nets): at least `⊇`, `⊤`, `⊥`, `√`.

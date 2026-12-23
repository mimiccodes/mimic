Added
- Complex numbers: the types `c128` (two `f64`) and `c64` (two `f32`), written `3j4`, `¯2j0.5`, `0j¯1` and printed the same way; `+ - × ÷`, negation, `==` and `≠` with real numbers on either side; `math::re`, `math::im`, `math::conj`, `math::abs`, `math::arg`, `math::complex`, `math::cis`, and `math::exp` and `math::sqrt` of a complex number. A complex number is a pair of floats in registers, and a list of them stores the pairs flat; `+/`, `×/`, `¨`, indexing, `∘.`, `⍉`, `⊠` and `+∙×` take them. Ordering one (`<`, `⌈`, `div`, …) is an error when checking (E0407).
- `⊗` (`kron`, `\6`): the tensor (Kronecker) product of two matrices or two vectors; of two numbers, their product.
- `†` (`adjoint`, `\'`): the conjugate transpose; for real numbers the same as `⍉`.
- Tutorial chapter 22, Numbers.
- `⍉` of a list of rows (`[[1 2] [3 4]]`) gives its columns as rows; before, it gave the list back unchanged (only matrices made by `⥊` were turned).

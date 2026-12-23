Added
- `math::fft(xs)` and `math::ifft(xs)`: the discrete Fourier transform of a list of numbers, complex or real, and its inverse, as a `[c128]`. Any length: a power of two by an iterative radix-2 transform whose first stages run block by block in cache, any other length by Bluestein's algorithm; large lists on all cores.
- The `linalg` module, on real matrices (lists of rows, or made by `⥊`; a result of the same kind): `linalg::lu` (partial pivoting), `linalg::lu_solve`, `linalg::qr` (Householder), `linalg::cholesky`, `linalg::det`, `linalg::inv` and `linalg::solve`, compiled C kernels whose large updates run on all cores.
- The `stats` module: `stats::mean`, `stats::variance` and `stats::stdev` (population, or `sample: true`), `stats::median`, `stats::quantile` (linear, numpy's default), `stats::covariance`, `stats::correlation`, `stats::histogram` and `stats::histogram_in`.
- Corpus benchmarks `lu` (LU of a 1,000 × 1,000 matrix and a system solved with it, against LAPACK through numpy) and `fft_map` (the FFT written with a parallel map per stage, as `fft` was); `fft` now multiplies its polynomials with `math::fft`.
- Tutorial chapter 22: Fourier transforms, linear algebra and statistics.
- `linalg`'s results are typed: on a list of rows, a matrix result is a `[[f64]]` (a vector right-hand side gives a `[f64]`), and `linalg::lu` and `linalg::qr` give records whose matrices are `[[f64]]` (`LU[M]`, `QR[M]`), so the code using them is compiled for those types, not the dynamic way.

Changed
- `⌹` solves and inverts by the `linalg` LU kernel (compiled C, partial pivoting) instead of Gauss–Jordan elimination written in Mimic; its messages are the same.
- `a +∙× b` whose shapes are known only when the program runs takes lists of rows (it stopped with "⊠ (matmul) works on arrays of numbers"), and gives rows back.

Gaps
- set gaps | An FFT written with `¨` is 6× C | ✅ 0.4.6: `math::fft`; `bench/fft` uses it, the `¨` version kept as `bench/fft_map` (its stages through the IR with complex numbers, 0.4.8)
- add gaps | Found by reviews of compiler changes | The Mimic IR does not take instances of generic records (`linalg::LU[M]`, `linalg::QR[M]`, `ui`'s `Step[S, M]`): a function holding one stays on the old path (typed, not the dynamic way; `MIMIC_IR=why` says "an expression of type `LU[[[f64]]]` it cannot take or embed"). Found typing `linalg`'s results, 2026-12-24 | none | 0.4.8

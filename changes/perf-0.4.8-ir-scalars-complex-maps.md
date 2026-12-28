Changed
- A map over a list of complex numbers (`zs ¨ (z => z * 0.6j0.7 + c)`), or one making them, is one fused loop, split over the cores when large, its function's complex arithmetic in registers. A map from complex numbers to numbers (`zs ¨ (z => math::abs(z))`) fuses with what reads it, a reduction included. The runtime's each boxed every element and called the function on it. 20 steps of a map over 200,000 c128s, then two reductions: 2,505 M → 393 M instructions on one core; `fft`, whose inverse transform's result is mapped to whole numbers, 18–31% faster on all three OSes. `MIMIC_COMPLEX_MAPS=0` gives the runtime's each, to compare (`tests/fixtures/run/complex_maps.mim`).

Fixed
- A list of complex numbers bound where a list of the other width is declared (`let h: [c64] = [1j1 2j0]`, `let h: [c64] = math::fft(xs)`) is made that list. It held c128s, which is also why such a `let` kept its function on the old code generator.
- A list of c128s allocated inline by an optimised build was given 8 bytes an element, not 16 (nothing made one there until this change).

Gaps
- set gaps | Complex numbers (`c64`, `c128`, 0.4.6) through the Mimic IR | 0.4.8 (every function through the IR); ✅ lists of complex numbers held by the IR, and single complex numbers in it (`tests/fixtures/run/ir_complex.mim`); ✅ maps over lists of them fused into one loop, their arithmetic in registers (`tests/fixtures/run/complex_maps.mim`). Left: the map is the old path's fused loop, embedded (not the IR's own map, which writes over a list held once), and not vectorised

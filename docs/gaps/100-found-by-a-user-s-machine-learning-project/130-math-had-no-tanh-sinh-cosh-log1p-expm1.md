| `math` had no `tanh`, `sinh`, `cosh`, `log1p`, `expm1`, `sigmoid` | ✅ added (libm calls that fuse into kernels; `sigmoid` without overflow) | 0.4.3 |

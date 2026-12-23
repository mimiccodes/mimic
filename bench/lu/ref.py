# LU with partial pivoting of a 1,000 x 1,000 splitmix64 matrix (numbers
# from -1 to 1) by LAPACK through numpy (scipy's lu_factor when present):
# a x = b solved for b = a x0, x0 = (i mod 7) - 3; the sum of x rounded, how
# many of x round to x0, and log10 |det a| x 1000, rounded (numpy's slogdet,
# independent of the LU above).
import numpy as np

def mix(v):
    x = (v + np.uint64(1)) * np.uint64(0x9E3779B97F4A7C15)
    x = (x ^ (x >> np.uint64(30))) * np.uint64(0xBF58476D1CE4E5B9)
    x = (x ^ (x >> np.uint64(27))) * np.uint64(0x94D049BB133111EB)
    return (x ^ (x >> np.uint64(31))) >> np.uint64(1)

n = 1000
with np.errstate(over="ignore"):
    k = np.arange(n * n, dtype=np.uint64)
    a = ((mix(k) % np.uint64(2001)).astype(np.int64) - 1000).reshape(n, n) / 1000.0
x0 = (np.arange(n) % 7 - 3).astype(np.float64)
x = np.linalg.solve(a, a @ x0)
r = np.rint(x).astype(np.int64)
sign, logdet = np.linalg.slogdet(a)
print(int(r.sum()), int((r == x0.astype(np.int64)).sum()), int(round(logdet / np.log(10) * 1000)))

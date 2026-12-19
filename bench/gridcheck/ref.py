# The reference for gridcheck (pure Python): 400,000 9 x 9 grids, each the
# sudoku pattern (3 (r mod 3) + r div 3 + c + t) mod 9 + 1 for a turn t from
# a 63-bit LCG, a third of them with two cells traded, each grid's rows,
# columns and 3 x 3 boxes checked to hold 1 ... 9 once, by sets. Prints how
# many grids are sudokus.
M = (1 << 64) - 1
DIGITS = set(range(1, 10))


def lcg(x):
    return ((x * 6364136223846793005 + 1442695040888963407) & M) >> 1


def sudoku(g):
    groups = list(g)
    groups += [[g[r][c] for r in range(9)] for c in range(9)]
    groups += [[g[3 * (b // 3) + i // 3][3 * (b % 3) + i % 3] for i in range(9)] for b in range(9)]
    return all(set(xs) == DIGITS for xs in groups)


x, good = 7, 0
for _ in range(400000):
    x1 = lcg(x)
    t = x1 % 9
    g = [[(3 * (r % 3) + r // 3 + c + t) % 9 + 1 for c in range(9)] for r in range(9)]
    x2 = lcg(x1)
    if x2 % 3 == 0:
        p, q = (x2 >> 8) % 81, (x2 >> 20) % 81
        g[p // 9][p % 9], g[q // 9][q % 9] = g[q // 9][q % 9], g[p // 9][p % 9]
    good += sudoku(g)
    x = x2
print(good)

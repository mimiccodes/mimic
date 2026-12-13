// gridcheck: 400,000 9 × 9 grids, each a sudoku pattern with its digits
// turned by a random number of places, a third of them with two cells
// (anywhere) traded, checked: every row, column and 3 × 3 box must hold
// 1 … 9 once (sorted, it is 1 … 9). Prints how many grids are sudokus.
#include <stdint.h>
#include <stdio.h>

static uint64_t lcg(uint64_t x) { return (x * 6364136223846793005ULL + 1442695040888963407ULL) >> 1; }

static int64_t pattern(int64_t r, int64_t c, int64_t t) { return (3 * (r % 3) + r / 3 + c + t) % 9 + 1; }

static int once_each(const int64_t *xs) {
    int64_t s[9];
    for (int i = 0; i < 9; i++) {  // insertion sort: nine numbers
        int64_t v = xs[i];
        int j = i;
        for (; j > 0 && s[j - 1] > v; j--) s[j] = s[j - 1];
        s[j] = v;
    }
    for (int i = 0; i < 9; i++)
        if (s[i] != i + 1) return 0;
    return 1;
}

static int sudoku(int64_t g[9][9]) {
    int64_t group[9];
    for (int r = 0; r < 9; r++)
        if (!once_each(g[r])) return 0;
    for (int c = 0; c < 9; c++) {
        for (int r = 0; r < 9; r++) group[r] = g[r][c];
        if (!once_each(group)) return 0;
    }
    for (int b = 0; b < 9; b++) {
        for (int i = 0; i < 9; i++) group[i] = g[3 * (b / 3) + i / 3][3 * (b % 3) + i % 3];
        if (!once_each(group)) return 0;
    }
    return 1;
}

int main(void) {
    uint64_t x = 7;
    int64_t good = 0;
    int64_t g[9][9];
    for (int n = 0; n < 400000; n++) {
        uint64_t x1 = lcg(x);
        int64_t t = (int64_t)(x1 % 9);
        for (int r = 0; r < 9; r++)
            for (int c = 0; c < 9; c++) g[r][c] = pattern(r, c, t);
        uint64_t x2 = lcg(x1);
        if (x2 % 3 == 0) {
            int p = (int)((x2 >> 8) % 81), q = (int)((x2 >> 20) % 81);
            int64_t a = g[p / 9][p % 9], b = g[q / 9][q % 9];
            g[p / 9][p % 9] = b;
            g[q / 9][q % 9] = a;
        }
        good += sudoku(g);
        x = x2;
    }
    printf("%lld\n", (long long)good);
    return 0;
}

#include <stdio.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>
#include <math.h>

// LU decomposition with partial pivoting of a 1,000 × 1,000 matrix of
// numbers from -1 to 1 (from splitmix64), then a x = b solved with it for
// b = a x0, x0 = (i mod 7) - 3: the sum of x rounded, how many of x round
// to x0, and log10 |det a| (from U's diagonal) × 1000, rounded.
static uint64_t mix(uint64_t v) {
    uint64_t x = (v + 1) * 0x9E3779B97F4A7C15ull;
    x = (x ^ x >> 30) * 0xBF58476D1CE4E5B9ull;
    x = (x ^ x >> 27) * 0x94D049BB133111EBull;
    return (x ^ x >> 31) >> 1;
}

int main(void) {
    const int64_t n = 1000;
    double *a = malloc(sizeof(double) * n * n), *b = malloc(sizeof(double) * n), *x0 = malloc(sizeof(double) * n);
    int64_t *perm = malloc(sizeof(int64_t) * n);
    for (int64_t i = 0; i < n; i++)
        for (int64_t j = 0; j < n; j++) a[i * n + j] = ((int64_t)(mix(i * n + j) % 2001) - 1000) / 1000.0;
    for (int64_t i = 0; i < n; i++) x0[i] = (double)(i % 7 - 3);
    for (int64_t i = 0; i < n; i++) {
        double s = 0;
        for (int64_t j = 0; j < n; j++) s += a[i * n + j] * x0[j];
        b[i] = s;
    }
    // the factors in place: L below the diagonal, U on and above it
    for (int64_t i = 0; i < n; i++) perm[i] = i;
    for (int64_t k = 0; k < n; k++) {
        int64_t p = k;
        for (int64_t i = k + 1; i < n; i++)
            if (fabs(a[i * n + k]) > fabs(a[p * n + k])) p = i;
        if (p != k) {
            for (int64_t c = 0; c < n; c++) {
                double t = a[k * n + c]; a[k * n + c] = a[p * n + c]; a[p * n + c] = t;
            }
            int64_t t = perm[k]; perm[k] = perm[p]; perm[p] = t;
        }
        for (int64_t i = k + 1; i < n; i++) {
            double l = a[i * n + k] / a[k * n + k];
            a[i * n + k] = l;
            for (int64_t c = k + 1; c < n; c++) a[i * n + c] -= l * a[k * n + c];
        }
    }
    double *x = malloc(sizeof(double) * n);
    for (int64_t i = 0; i < n; i++) {
        double s = b[perm[i]];
        for (int64_t c = 0; c < i; c++) s -= a[i * n + c] * x[c];
        x[i] = s;
    }
    for (int64_t i = n - 1; i >= 0; i--) {
        double s = x[i];
        for (int64_t c = i + 1; c < n; c++) s -= a[i * n + c] * x[c];
        x[i] = s / a[i * n + i];
    }
    int64_t sum = 0, ok = 0;
    double ld = 0;
    for (int64_t i = 0; i < n; i++) {
        int64_t r = (int64_t)round(x[i]);
        sum += r;
        ok += r == (int64_t)x0[i];
        ld += log10(fabs(a[i * n + i]));
    }
    printf("%lld %lld %lld\n", (long long)sum, (long long)ok, (long long)round(ld * 1000));
    return 0;
}

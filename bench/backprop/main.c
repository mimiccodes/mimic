// backprop: see main.mim. The three products of a layer's training step,
// 100 steps.
#include <math.h>
#include <stdio.h>
#include <stdlib.h>

enum { N = 256, D = 192, K = 128, STEPS = 100 };

// v mod m, from 0 to m - 1 (v a whole number)
static double wrap(double v, double m) { return fmod(fmod(v, m) + m, m); }

int main(void) {
    double *x = malloc(sizeof(double) * N * D), *w = malloc(sizeof(double) * D * K);
    double *x0 = malloc(sizeof(double) * N * D), *w0 = malloc(sizeof(double) * D * K), *wt = malloc(sizeof(double) * K * D);
    double *h = malloc(sizeof(double) * N * K), *gw = malloc(sizeof(double) * D * K), *gx = malloc(sizeof(double) * N * D);
    for (long i = 0; i < N * D; i++) x[i] = x0[i] = (double)((i * 7 + i / D) % 7 - 3);
    for (long i = 0; i < D * K; i++) w[i] = w0[i] = (double)((i * 3 + i / K) % 5 - 2);
    for (int s = 0; s < STEPS; s++) {
        // h = x w
        for (int i = 0; i < N; i++) {
            double *hr = h + i * K;
            for (int j = 0; j < K; j++) hr[j] = 0;
            for (int p = 0; p < D; p++) {
                double a = x[i * D + p];
                const double *wr = w + p * K;
                for (int j = 0; j < K; j++) hr[j] += a * wr[j];
            }
        }
        // gw = xᵀ h
        for (int i = 0; i < D * K; i++) gw[i] = 0;
        for (int p = 0; p < N; p++)
            for (int i = 0; i < D; i++) {
                double a = x[p * D + i];
                const double *hr = h + p * K;
                double *g = gw + i * K;
                for (int j = 0; j < K; j++) g[j] += a * hr[j];
            }
        // gx = h wᵀ (wᵀ copied, so the inner loop runs along rows)
        for (int p = 0; p < D; p++)
            for (int j = 0; j < K; j++) wt[j * D + p] = w[p * K + j];
        for (int i = 0; i < N; i++) {
            double *g = gx + i * D;
            for (int j = 0; j < D; j++) g[j] = 0;
            for (int p = 0; p < K; p++) {
                double a = h[i * K + p];
                const double *wr = wt + p * D;
                for (int j = 0; j < D; j++) g[j] += a * wr[j];
            }
        }
        for (int i = 0; i < D * K; i++) w[i] = wrap(w[i] + w0[i] + gw[i], 5.0) - 2.0;
        for (int i = 0; i < N * D; i++) x[i] = wrap(x[i] + x0[i] + gx[i], 7.0) - 3.0;
    }
    double sx = 0, sw = 0;
    for (int i = 0; i < N * D; i++) sx += x[i];
    for (int i = 0; i < D * K; i++) sw += w[i];
    printf("%.1f\n%.1f\n", sx, sw);
    free(x), free(w), free(x0), free(w0), free(wt), free(h), free(gw), free(gx);
    return 0;
}

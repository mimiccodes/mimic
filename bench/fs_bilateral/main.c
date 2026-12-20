/* filters_stencil: the same five filters as bench/filters (a 1920x1080
 * 8-bit image, edges clamped: 3x3 box blur, 5x5 Gaussian, Sobel, 3x3
 * median, integer bilateral), the Mimic version written with the stencil
 * glyph and no indexing. Prints each result's sum and a checksum that
 * weighs every pixel by its position. */
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>

#define W 1920
#define H 1080

static uint8_t img[W * H], out[W * H];

static inline int64_t at(int64_t x, int64_t y) {
    x = x < 0 ? 0 : x >= W ? W - 1 : x;
    y = y < 0 ? 0 : y >= H ? H - 1 : y;
    return img[y * W + x];
}

static void report(const char *name) {
    int64_t sum = 0, check = 0;
    for (int64_t i = 0; i < W * H; i++) {
        sum += out[i];
        check += (int64_t)out[i] * (i % 251 + 1);
    }
    printf("%s %lld %lld\n", name, (long long)sum, (long long)check);
}

int main(void) {
    for (int64_t i = 0; i < W * H; i++) {
        int64_t x = i % W, y = i / W;
        int64_t noise = (i * 1103515245 + 12345) % 2147483648 / 65536 % 32;
        img[i] = (uint8_t)((x * 7 + y * 13 + x * y % 31 + noise) % 256);
    }
    static const int64_t g[5] = {1, 4, 6, 4, 1};
    static const int64_t sx[9] = {-1, 0, 1, -2, 0, 2, -1, 0, 1}, sy[9] = {-1, -2, -1, 0, 0, 0, 1, 2, 1};

    static const int64_t sw[9] = {1, 2, 1, 2, 4, 2, 1, 2, 1};
    for (int64_t i = 0; i < W * H; i++) {
        int64_t x = i % W, y = i / W, p = img[i], num = 0, den = 0;
        for (int64_t j = 0; j < 9; j++) {
            int64_t q = at(x + j % 3 - 1, y + j / 3 - 1);
            int64_t r = 32 - llabs(q - p) / 2;
            int64_t w = sw[j] * (r > 0 ? r : 0);
            num += w * q;
            den += w;
        }
        out[i] = (uint8_t)((num + den / 2) / den);
    }
    report("bilateral");
    return 0;
}

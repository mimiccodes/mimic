/* mapcount: a map of whole numbers to whole numbers, a hash table with open
 * addressing and linear probing grown by doubling: 2,000,000 keys
 * (mix(i) % 200,003, from splitmix64) counted, each adding i % 7 + 1; then
 * keys q * 7 % 400,000 for q below 1,000,000 looked up. Prints the distinct
 * keys, the sum of the totals, how many lookups found their key and the sum
 * of what they found. */
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>

static int64_t mix(int64_t v) {
    uint64_t x = (uint64_t)(v + 1) * 0x9E3779B97F4A7C15ull;
    x = (x ^ x >> 30) * 0xBF58476D1CE4E5B9ull;
    x = (x ^ x >> 27) * 0x94D049BB133111EBull;
    return (int64_t)((x ^ x >> 31) >> 1);
}

typedef struct {
    int64_t *k, *v;
    char *used;
    int64_t cap, n;
} map;

static uint64_t h(int64_t k) {
    uint64_t x = (uint64_t)k * 0x9E3779B97F4A7C15ull;
    return x ^ x >> 29;
}

static int64_t slot(const map *m, int64_t k) {
    int64_t s = (int64_t)(h(k) & (uint64_t)(m->cap - 1));
    while (m->used[s] && m->k[s] != k) s = (s + 1) & (m->cap - 1);
    return s;
}

static void grow(map *m) {
    map g = {calloc(2 * m->cap, 8), calloc(2 * m->cap, 8), calloc(2 * m->cap, 1), 2 * m->cap, m->n};
    for (int64_t s = 0; s < m->cap; s++)
        if (m->used[s]) {
            int64_t t = slot(&g, m->k[s]);
            g.used[t] = 1, g.k[t] = m->k[s], g.v[t] = m->v[s];
        }
    free(m->k), free(m->v), free(m->used);
    *m = g;
}

int main(void) {
    map m = {calloc(16, 8), calloc(16, 8), calloc(16, 1), 16, 0};
    for (int64_t i = 0; i < 2000000; i++) {
        int64_t k = mix(i) % 200003, s = slot(&m, k);
        if (!m.used[s]) {
            if (2 * (m.n + 1) > m.cap) {
                grow(&m);
                s = slot(&m, k);
            }
            m.used[s] = 1, m.k[s] = k, m.v[s] = 0, m.n++;
        }
        m.v[s] += i % 7 + 1;
    }
    int64_t total = 0, found = 0, got = 0;
    for (int64_t s = 0; s < m.cap; s++)
        if (m.used[s]) total += m.v[s];
    for (int64_t q = 0; q < 1000000; q++) {
        int64_t k = q * 7 % 400000, s = slot(&m, k);
        if (m.used[s]) found++, got += m.v[s];
    }
    printf("%lld %lld %lld %lld\n", (long long)m.n, (long long)total, (long long)found, (long long)got);
    return 0;
}

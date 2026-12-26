// headers: 400,000 TCP/IP packets (IPv4 and TCP headers with options of
// 0 to 12 bytes, a payload of 0 to 63 bytes; every field from splitmix64),
// each built, then all of them parsed 25 times: the version, header
// lengths, total length, flags, addresses, ports and sequence number read,
// the payload's first byte added. Prints the number of bytes made and a
// checksum of every field parsed.
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#define N 400000
#define ROUNDS 25

static int64_t mix(int64_t v) {
    uint64_t x = (uint64_t)(v + 1) * 0x9E3779B97F4A7C15ull;
    x = (x ^ x >> 30) * 0xBF58476D1CE4E5B9ull;
    x = (x ^ x >> 27) * 0x94D049BB133111EBull;
    return (int64_t)((x ^ x >> 31) >> 1);
}

static void put16(uint8_t *p, uint32_t v) { p[0] = (uint8_t)(v >> 8); p[1] = (uint8_t)v; }
static void put32(uint8_t *p, uint32_t v) { put16(p, v >> 16); put16(p + 2, v); }
static uint32_t get16(const uint8_t *p) { uint16_t v; memcpy(&v, p, 2); return __builtin_bswap16(v); }
static uint32_t get32(const uint8_t *p) { uint32_t v; memcpy(&v, p, 4); return __builtin_bswap32(v); }

static int64_t build(uint8_t *p, int64_t i) {
    int64_t r = mix(i), s = mix(i + 1000000007);
    int64_t ihl = 5 + (r & 3), off = 5 + (r >> 2 & 3), plen = r >> 4 & 63;
    int64_t total = 4 * (ihl + off) + plen;
    p[0] = (uint8_t)(4 << 4 | ihl);
    p[1] = 0;
    put16(p + 2, (uint32_t)total);
    put16(p + 4, (uint32_t)(i & 65535));
    put16(p + 6, 2 << 13);
    p[8] = 64;
    p[9] = 6;
    put16(p + 10, 0);
    put32(p + 12, (uint32_t)(s & 0xFFFFFFFF));
    put32(p + 16, (uint32_t)(s >> 32));
    uint8_t *q = p + 20;
    for (int64_t k = 0; k < 4 * (ihl - 5); k++) *q++ = (uint8_t)(k + 1);
    put16(q, (uint32_t)(r >> 10 & 65535));
    put16(q + 2, (uint32_t)(r >> 26 & 65535));
    put32(q + 4, (uint32_t)(r >> 30 & 0xFFFFFFFF));
    put32(q + 8, 0);
    put16(q + 12, (uint32_t)(off << 12 | (r >> 42 & 511)));
    put16(q + 14, 65535);
    put16(q + 16, 0);
    put16(q + 18, 0);
    q += 20;
    for (int64_t k = 0; k < 4 * (off - 5); k++) *q++ = (uint8_t)(2 * k + 1);
    for (int64_t k = 0; k < plen; k++) *q++ = (uint8_t)((i + k) & 255);
    return q - p;
}

static int64_t parse(const uint8_t *d, int64_t n) {
    if (n < 20 || d[0] >> 4 != 4) return -1;
    int64_t ihl = d[0] & 15, total = get16(d + 2), frag = get16(d + 6) & 0x1FFF;
    if (d[9] != 6 || ihl < 5 || n < 4 * ihl + 20) return -1;
    int64_t src = get32(d + 12), dst = get32(d + 16);
    const uint8_t *t = d + 4 * ihl;
    int64_t sport = get16(t), dport = get16(t + 2), seq = get32(t + 4);
    int64_t w = get16(t + 12), off = w >> 12, flags = w & 511;
    int64_t plen = total - 4 * (ihl + off);
    if (off < 5 || plen < 0 || 4 * (ihl + off) + plen != n || frag != 0) return -1;
    const uint8_t *payload = t + 4 * off;
    return (src ^ dst) + sport * 3 + dport * 5 + seq + flags * 7 + total + (plen > 0 ? payload[0] : 0);
}

int main(void) {
    uint8_t *buf = malloc((size_t)N * 160);
    int64_t *at = malloc(sizeof(int64_t) * (N + 1));
    at[0] = 0;
    for (int64_t i = 0; i < N; i++) at[i + 1] = at[i] + build(buf + at[i], i);
    printf("%lld\n", (long long)at[N]);
    int64_t sum = 0;
    for (int r = 0; r < ROUNDS; r++) {
        int64_t s = 0;
        for (int64_t i = 0; i < N; i++) s += parse(buf + at[i], at[i + 1] - at[i]);
        sum = (sum + s) % 1000000000000007LL;
    }
    printf("%lld\n", (long long)sum);
    free(buf);
    free(at);
    return 0;
}

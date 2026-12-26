/* compress::deflate and compress::inflate (0.4.7), with their zlib (RFC
 * 1950) and gzip (RFC 1952) wrappers: DEFLATE (RFC 1951) written here, no
 * library, so a program stays one self-contained file on every system.
 * Included at the end of mimic_rt.c (same translation unit), after
 * mimic_io.c, whose ok_of, err_of and need_bytes it uses.
 *
 * deflate: LZ77 over the whole input (it is all in memory, so the window is
 * the input itself) with hash chains, greedy at levels 1 … 3 and lazy at
 * 4 … 9 with zlib's search limits, in blocks of up to 16,383 symbols each
 * sent the cheapest of three ways (stored, fixed or dynamic Huffman codes,
 * the latter limited to 15 bits). Level 0 stores.
 *
 * inflate: the three block types, decoded through tables (10 bits for
 * lengths and literals, 8 for distances, a second level for longer codes),
 * with a 64-bit bit buffer refilled 8 bytes at a time. Bad input gives an
 * error, never a read or a write outside the buffers. */

/* ---- checksums ------------------------------------------------------------ */

static uint32_t zf_crc_t[8][256];
static int zf_crc_ready;

static void zf_crc_init(void) {
    if (__atomic_load_n(&zf_crc_ready, __ATOMIC_ACQUIRE)) return;
    /* (two threads at once write the same numbers) */
    for (uint32_t i = 0; i < 256; i++) {
        uint32_t c = i;
        for (int k = 0; k < 8; k++) c = c & 1 ? 0xEDB88320u ^ c >> 1 : c >> 1;
        zf_crc_t[0][i] = c;
    }
    for (int t = 1; t < 8; t++)
        for (int i = 0; i < 256; i++) zf_crc_t[t][i] = zf_crc_t[t - 1][i] >> 8 ^ zf_crc_t[0][zf_crc_t[t - 1][i] & 255];
    __atomic_store_n(&zf_crc_ready, 1, __ATOMIC_RELEASE);
}

/* CRC-32 (as hash::crc32), eight bytes a step */
static uint32_t zf_crc32(uint32_t crc, const uint8_t *p, size_t n) {
    zf_crc_init();
    crc = ~crc;
#if defined(__ARM_FEATURE_CRC32)
    /* the instructions arm64 has for this very polynomial */
    while (n >= 8) {
        uint64_t v;
        memcpy(&v, p, 8);
        crc = __builtin_arm_crc32d(crc, v);
        p += 8;
        n -= 8;
    }
#elif defined(__BYTE_ORDER__) && __BYTE_ORDER__ == __ORDER_LITTLE_ENDIAN__
    while (n >= 8) {
        uint32_t a, b;
        memcpy(&a, p, 4);
        memcpy(&b, p + 4, 4);
        a ^= crc;
        crc = zf_crc_t[7][a & 255] ^ zf_crc_t[6][a >> 8 & 255] ^ zf_crc_t[5][a >> 16 & 255] ^ zf_crc_t[4][a >> 24] ^
              zf_crc_t[3][b & 255] ^ zf_crc_t[2][b >> 8 & 255] ^ zf_crc_t[1][b >> 16 & 255] ^ zf_crc_t[0][b >> 24];
        p += 8;
        n -= 8;
    }
#endif
    while (n--) crc = zf_crc_t[0][(crc ^ *p++) & 255] ^ crc >> 8;
    return ~crc;
}

/* Adler-32 (as hash::adler32), in runs of 3,808 bytes: over a run, a
 * grows by the bytes' sum and b by a × the run's length plus each byte times
 * the number of bytes from it to the run's end, sums the compiler can keep
 * in vector lanes; neither passes 32 bits before the run's remainder */
static uint32_t zf_adler32(uint32_t adler, const uint8_t *p, size_t n) {
    uint32_t a = adler & 0xFFFF, b = adler >> 16;
    while (n) {
        uint32_t k = n < 3808 ? (uint32_t)n : 3808;
        uint32_t sa = 0, sb = 0;
        for (uint32_t i = 0; i < k; i++) {
            sa += p[i];
            sb += (k - i) * (uint32_t)p[i];
        }
        b = (b + a * k + sb) % 65521;
        a = (a + sa) % 65521;
        p += k;
        n -= k;
    }
    return b << 16 | a;
}

/* ---- the code tables both sides share ------------------------------------ */

static const uint16_t zf_len_base[29] = {3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31, 35, 43, 51, 59, 67, 83, 99, 115, 131, 163, 195, 227, 258};
static const uint8_t zf_len_extra[29] = {0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 0};
static const uint16_t zf_dist_base[30] = {1, 2, 3, 4, 5, 7, 9, 13, 17, 25, 33, 49, 65, 97, 129, 193, 257, 385, 513, 769, 1025, 1537, 2049, 3073, 4097, 6145, 8193, 12289, 16385, 24577};
static const uint8_t zf_dist_extra[30] = {0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8, 8, 9, 9, 10, 10, 11, 11, 12, 12, 13, 13};
/* the order the code-length code's lengths are sent in */
static const uint8_t zf_cl_order[19] = {16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15};

static uint64_t zf_load64(const uint8_t *p) {
    uint64_t v;
    memcpy(&v, p, 8);
#if defined(__BYTE_ORDER__) && __BYTE_ORDER__ == __ORDER_BIG_ENDIAN__
    v = __builtin_bswap64(v);
#endif
    return v;
}

static void zf_store64(uint8_t *p, uint64_t v) {
#if defined(__BYTE_ORDER__) && __BYTE_ORDER__ == __ORDER_BIG_ENDIAN__
    v = __builtin_bswap64(v);
#endif
    memcpy(p, &v, 8);
}

/* ==== inflate ============================================================== */

/* A table entry: bits 0-7 the code's length (in a second-level table, past
 * the first level's bits; in a first-level link, the bits of its table),
 * bits 8-11 the extra bits, then what it is, and bits 16-31 its value (a
 * literal, a length or distance base, a link's offset). */
#define ZF_LIT 0x1000u
#define ZF_EOB 0x2000u
#define ZF_SUB 0x4000u
#define ZF_BAD 0x8000u
#define ZF_LBITS 10
#define ZF_DBITS 8
/* the first level and, at most, a table of 32 for each long code */
#define ZF_LSIZE ((1 << ZF_LBITS) + 288 * 32)
#define ZF_DSIZE ((1 << ZF_DBITS) + 32 * 128)

typedef struct {
    const uint8_t *p, *end;
    uint64_t bb;    /* the bits not yet used, the next lowest */
    unsigned bc;    /* how many */
    unsigned over;  /* zero bytes given past the end of the input */
    uint8_t *out;   /* the output so far, `cap` long (with 16 bytes spare) */
    size_t len, cap;
    const char *err;
    uint32_t lt[ZF_LSIZE], dt[ZF_DSIZE];
} zf_in;

/* The table for the code given by `lens` (n symbols): first level `tb`
 * bits. info[s] is the symbol's entry without its length. 0, or the error.
 * An incomplete code is allowed when it has one code of one bit (as zlib
 * allows), or none at all; a missing code reads as ZF_BAD. */
static const char *zf_table(uint32_t *t, int tb, const uint8_t *lens, int n, const uint32_t *info, int size) {
    int count[16] = {0}, maxlen = 0;
    for (int s = 0; s < n; s++) count[lens[s]]++;
    count[0] = 0;
    int left = 1;
    for (int l = 1; l <= 15; l++) {
        left = (left << 1) - count[l];
        if (left < 0) return "a set of codes that is over-subscribed";
        if (count[l]) maxlen = l;
    }
    if (left > 0 && maxlen > 1) return "a set of codes that is incomplete";
    /* the first code of each length, then each symbol's code reversed (the
     * stream holds a code's first bit lowest) */
    unsigned next[16];
    unsigned code = 0;
    for (int l = 1; l <= 15; l++) {
        code = (code + (unsigned)count[l - 1]) << 1;
        next[l] = code;
    }
    /* the second-level tables' sizes: the longest code under each prefix */
    uint8_t sub[1 << ZF_LBITS];
    int top = 1 << tb;
    memset(sub, 0, (size_t)top);
    for (int i = 0; i < top; i++) t[i] = ZF_BAD;
    unsigned codes[288];
    for (int s = 0; s < n; s++) {
        int l = lens[s];
        if (!l) continue;
        unsigned c = next[l]++, r = 0;
        for (int k = 0; k < l; k++) r |= (c >> k & 1) << (l - 1 - k);
        codes[s] = r;
        if (l > tb) {
            unsigned pre = r & (unsigned)(top - 1);
            if (l - tb > sub[pre]) sub[pre] = (uint8_t)(l - tb);
        }
    }
    int at = top;
    uint32_t off[1 << ZF_LBITS];
    for (int pre = 0; pre < top; pre++)
        if (sub[pre]) {
            if (at + (1 << sub[pre]) > size) return "a set of codes too large";
            off[pre] = (uint32_t)at;
            t[pre] = ZF_SUB | (uint32_t)at << 16 | sub[pre];
            for (int i = 0; i < 1 << sub[pre]; i++) t[at + i] = ZF_BAD;
            at += 1 << sub[pre];
        }
    for (int s = 0; s < n; s++) {
        int l = lens[s];
        if (!l) continue;
        unsigned r = codes[s];
        if (l <= tb) {
            for (unsigned i = r; i < (unsigned)top; i += 1u << l) t[i] = info[s] | (uint32_t)l;
        } else {
            unsigned pre = r & (unsigned)(top - 1), sb = sub[pre], hi = r >> tb, ll = (unsigned)l - (unsigned)tb;
            for (unsigned i = hi; i < 1u << sb; i += 1u << ll) t[off[pre] + i] = info[s] | ll;
        }
    }
    return 0;
}

static uint32_t zf_lit_info[288], zf_dist_info[32], zf_cl_info[19];
static int zf_info_ready;

static void zf_info_init(void) {
    if (__atomic_load_n(&zf_info_ready, __ATOMIC_ACQUIRE)) return;
    for (uint32_t s = 0; s < 256; s++) zf_lit_info[s] = ZF_LIT | s << 16;
    zf_lit_info[256] = ZF_EOB;
    for (int s = 257; s < 286; s++) zf_lit_info[s] = (uint32_t)zf_len_base[s - 257] << 16 | (uint32_t)zf_len_extra[s - 257] << 8;
    zf_lit_info[286] = zf_lit_info[287] = ZF_BAD;
    for (int s = 0; s < 30; s++) zf_dist_info[s] = (uint32_t)zf_dist_base[s] << 16 | (uint32_t)zf_dist_extra[s] << 8;
    zf_dist_info[30] = zf_dist_info[31] = ZF_BAD;
    for (uint32_t s = 0; s < 19; s++) zf_cl_info[s] = s << 16;
    __atomic_store_n(&zf_info_ready, 1, __ATOMIC_RELEASE);
}

/* at least 56 bits in the buffer (past the end of the input, zeros, counted
 * in `over`) */
static inline void zf_refill(zf_in *s) {
    if (s->end - s->p >= 8) {
        s->bb |= zf_load64(s->p) << s->bc;
        s->p += (63 - s->bc) >> 3;
        s->bc |= 56;
    } else {
        while (s->bc <= 56) {
            if (s->p < s->end) s->bb |= (uint64_t)*s->p++ << s->bc;
            else s->over++;
            s->bc += 8;
        }
    }
}

/* the bits used so far are all from the input */
static inline int zf_short(const zf_in *s) { return s->bc < 8 * s->over; }

static inline uint32_t zf_bits(zf_in *s, unsigned n) {
    uint32_t v = (uint32_t)(s->bb & ((1ull << n) - 1));
    s->bb >>= n;
    s->bc -= n;
    return v;
}

static int zf_grow(zf_in *s, size_t need) {
    if (s->cap - s->len >= need + 16) return 1;
    size_t cap = s->cap * 2;
    while (cap - s->len < need + 16) cap *= 2;
    uint8_t *o = (uint8_t *)realloc(s->out, cap);
    if (!o) mim_panic("compress: out of memory");
    s->out = o;
    s->cap = cap;
    return 1;
}

static inline uint32_t zf_decode(zf_in *s, const uint32_t *t, unsigned tb) {
    uint32_t e = t[s->bb & ((1u << tb) - 1)];
    if (e & ZF_SUB) {
        s->bb >>= tb;
        s->bc -= tb;
        e = t[(e >> 16) + (s->bb & ((1u << (e & 255)) - 1))];
    }
    s->bb >>= e & 255;
    s->bc -= e & 255;
    return e;
}

/* a block's codes, decoded until its end (the state in locals: a byte
 * written could otherwise be the bit buffer, as far as C knows) */
static int zf_codes(zf_in *s) {
    const uint32_t *lt = s->lt, *dt = s->dt;
    const uint8_t *p = s->p, *end = s->end;
    uint64_t bb = s->bb;
    unsigned bc = s->bc, over = s->over;
    uint8_t *out = s->out;
    size_t len = s->len, cap = s->cap;
    const char *err = "the data ends early";
    int ok = 0;
    const uint64_t lmask = (1u << ZF_LBITS) - 1, dmask = (1u << ZF_DBITS) - 1;
    for (;;) {
        if (cap - len < 258 + 16) {
            s->len = len;
            zf_grow(s, 258);
            out = s->out;
            cap = s->cap;
        }
        /* at least 56 bits: a length, a distance and their extra bits */
        if (end - p >= 8) {
            bb |= zf_load64(p) << bc;
            p += (63 - bc) >> 3;
            bc |= 56;
        } else {
            while (bc <= 56) {
                if (p < end) bb |= (uint64_t)*p++ << bc;
                else over++;
                bc += 8;
            }
        }
        uint32_t e = lt[bb & lmask];
        if (e & ZF_SUB) {
            bb >>= ZF_LBITS;
            bc -= ZF_LBITS;
            e = lt[(e >> 16) + (bb & ((1u << (e & 255)) - 1))];
        }
        bb >>= e & 255;
        bc -= e & 255;
        if (e & ZF_LIT) {
            out[len++] = (uint8_t)(e >> 16);
            /* a second literal from the same bits (a code is at most 15) */
            uint32_t e2 = lt[bb & lmask];
            if ((e2 & (ZF_LIT | ZF_SUB)) == ZF_LIT) {
                bb >>= e2 & 255;
                bc -= e2 & 255;
                out[len++] = (uint8_t)(e2 >> 16);
            }
            if (over && bc < 8 * over) break;
            continue;
        }
        if (e & (ZF_EOB | ZF_BAD)) {
            if (bc < 8 * over) break;
            if (e & ZF_BAD) err = "an invalid length or literal code";
            else ok = 1;
            break;
        }
        unsigned x = e >> 8 & 15;
        size_t n = (e >> 16) + (size_t)(bb & ((1u << x) - 1));
        bb >>= x;
        bc -= x;
        uint32_t d = dt[bb & dmask];
        if (d & ZF_SUB) {
            bb >>= ZF_DBITS;
            bc -= ZF_DBITS;
            d = dt[(d >> 16) + (bb & ((1u << (d & 255)) - 1))];
        }
        bb >>= d & 255;
        bc -= d & 255;
        x = d >> 8 & 15;
        size_t dist = (d >> 16) + (size_t)(bb & ((1u << x) - 1));
        bb >>= x;
        bc -= x;
        if (bc < 8 * over) break;
        if (d & ZF_BAD) { err = "an invalid distance code"; break; }
        if (dist > len) { err = "a distance back past the start of the data"; break; }
        uint8_t *o = out + len;
        const uint8_t *from = o - dist;
        len += n;
        if (dist >= 8) {
            /* eight bytes at a time, past the end into the spare bytes */
            zf_store64(o, zf_load64(from));
            zf_store64(o + 8, zf_load64(from + 8));
            for (size_t k = 16; k < n; k += 8) zf_store64(o + k, zf_load64(from + k));
        } else if (dist == 1) {
            memset(o, *from, n);
        } else {
            /* a short period: its first 8 bytes one by one, then words
             * from a whole number of periods back, 8 bytes (2 and 4) or 4
             * (3, 5, 6, 7) at a time, a source always already written */
            for (size_t k = 0; k < 8; k++) o[k] = from[k];
            if (dist == 2 || dist == 4) {
                for (size_t k = 8; k < n; k += 8) zf_store64(o + k, zf_load64(o + k - 8));
            } else {
                size_t back = dist == 3 ? 6 : dist;
                for (size_t k = 8; k < n; k += 4) {
                    uint32_t w;
                    memcpy(&w, o + k - back, 4);
                    memcpy(o + k, &w, 4);
                }
            }
        }
    }
    s->p = p;
    s->bb = bb;
    s->bc = bc;
    s->over = over;
    s->len = len;
    if (!ok) s->err = err;
    return ok;
}

static int zf_stored(zf_in *s) {
    /* to the byte: the whole bytes still in the buffer go back */
    s->bb >>= s->bc & 7;
    s->bc &= ~7u;
    if (zf_short(s)) { s->err = "the data ends early"; return 0; }
    s->p -= s->bc / 8 - s->over;
    s->bb = 0;
    s->bc = 0;
    s->over = 0;
    if (s->end - s->p < 4) { s->err = "the data ends early"; return 0; }
    unsigned n = s->p[0] | s->p[1] << 8, nn = s->p[2] | s->p[3] << 8;
    s->p += 4;
    if (n != (~nn & 0xFFFF)) { s->err = "a stored block whose length does not match its complement"; return 0; }
    if ((size_t)(s->end - s->p) < n) { s->err = "the data ends early"; return 0; }
    zf_grow(s, n);
    memcpy(s->out + s->len, s->p, n);
    s->len += n;
    s->p += n;
    return 1;
}

static int zf_fixed(zf_in *s) {
    uint8_t lens[320];
    int i = 0;
    for (; i < 144; i++) lens[i] = 8;
    for (; i < 256; i++) lens[i] = 9;
    for (; i < 280; i++) lens[i] = 7;
    for (; i < 288; i++) lens[i] = 8;
    for (; i < 320; i++) lens[i] = 5;
    zf_table(s->lt, ZF_LBITS, lens, 288, zf_lit_info, ZF_LSIZE);
    zf_table(s->dt, ZF_DBITS, lens + 288, 32, zf_dist_info, ZF_DSIZE);
    return zf_codes(s);
}

static int zf_dynamic(zf_in *s) {
    zf_refill(s);
    unsigned nlit = zf_bits(s, 5) + 257, ndist = zf_bits(s, 5) + 1, ncl = zf_bits(s, 4) + 4;
    if (nlit > 286 || ndist > 30) { s->err = "too many length or distance codes"; return 0; }
    uint8_t cl[19] = {0};
    zf_refill(s);
    for (unsigned i = 0; i < ncl; i++) cl[zf_cl_order[i]] = (uint8_t)zf_bits(s, 3);
    if (zf_short(s)) { s->err = "the data ends early"; return 0; }
    uint32_t ct[1 << 7];
    const char *err = zf_table(ct, 7, cl, 19, zf_cl_info, 1 << 7);
    if (err) { s->err = err; return 0; }
    uint8_t lens[286 + 30];
    unsigned at = 0, total = nlit + ndist;
    while (at < total) {
        zf_refill(s);
        uint32_t e = zf_decode(s, ct, 7);
        if (e & ZF_BAD) { s->err = zf_short(s) ? "the data ends early" : "an invalid code-length code"; return 0; }
        unsigned sym = e >> 16, rep, v;
        if (sym < 16) { lens[at++] = (uint8_t)sym; continue; }
        if (sym == 16) {
            if (!at) { s->err = "a repeated code length with none before it"; return 0; }
            v = lens[at - 1];
            rep = 3 + zf_bits(s, 2);
        } else if (sym == 17) {
            v = 0;
            rep = 3 + zf_bits(s, 3);
        } else {
            v = 0;
            rep = 11 + zf_bits(s, 7);
        }
        if (at + rep > total) { s->err = "code lengths past their count"; return 0; }
        while (rep--) lens[at++] = (uint8_t)v;
    }
    if (zf_short(s)) { s->err = "the data ends early"; return 0; }
    if (!lens[256]) { s->err = "a block with no end-of-block code"; return 0; }
    err = zf_table(s->lt, ZF_LBITS, lens, (int)nlit, zf_lit_info, ZF_LSIZE);
    if (!err) err = zf_table(s->dt, ZF_DBITS, lens + nlit, (int)ndist, zf_dist_info, ZF_DSIZE);
    if (err) { s->err = err; return 0; }
    return zf_codes(s);
}

/* Raw DEFLATE from in[0 … n): the output in s (s->out malloc'd); 1 or 0
 * with s->err. *used: the input bytes the stream took (to the byte after its
 * last bit). */
static int zf_inflate(zf_in *s, const uint8_t *in, size_t n, size_t hint, size_t *used) {
    zf_info_init();
    s->p = in;
    s->end = in + n;
    s->bb = 0;
    s->bc = 0;
    s->over = 0;
    s->len = 0;
    s->err = 0;
    if (!s->out) {
        s->cap = hint > 64 ? hint + 16 : 64;
        s->out = (uint8_t *)malloc(s->cap);
        if (!s->out) mim_panic("compress: out of memory");
    }
    int last = 0;
    while (!last) {
        zf_refill(s);
        if (zf_short(s)) { s->err = "the data ends early"; return 0; }
        last = (int)zf_bits(s, 1);
        unsigned type = zf_bits(s, 2);
        if (zf_short(s)) { s->err = "the data ends early"; return 0; }
        int ok = type == 0 ? zf_stored(s) : type == 1 ? zf_fixed(s) : type == 2 ? zf_dynamic(s) : (s->err = "a block of type 3, which does not exist", 0);
        if (!ok) return 0;
    }
    /* the whole bytes still in the buffer were not used */
    *used = (size_t)(s->p - in) - (s->bc / 8 - s->over);
    return 1;
}

/* ==== deflate ============================================================== */

#define ZF_WSIZE 32768
#define ZF_HBITS 15
#define ZF_SYMS 16383

/* each level's search: a match this long or longer is searched with a
 * quarter of the chain; no lazy look when the match is this long (levels
 * 1-3: positions inside a match no longer than this are hashed); stop at
 * this length; follow the chain this far (zlib's numbers) */
static const uint16_t zf_levels[10][4] = {
    {0, 0, 0, 0}, {4, 4, 8, 4}, {4, 5, 16, 8}, {4, 6, 32, 32}, {4, 4, 16, 16},
    {8, 16, 32, 32}, {8, 16, 128, 128}, {8, 32, 128, 256}, {32, 128, 258, 1024}, {32, 258, 258, 4096},
};

typedef struct {
    uint8_t *out;
    size_t len, cap;
    uint64_t bb;
    unsigned bc;
    /* the block being gathered: per symbol, the distance (0: a literal) and
     * the length - 3 or the literal */
    uint16_t sd[ZF_SYMS];
    uint8_t sl[ZF_SYMS];
    unsigned nsym;
    uint32_t lf[286], df[30];
    uint32_t head[1 << ZF_HBITS], prev[ZF_WSIZE];
} zf_out;

static uint8_t zf_len_sym[256];  /* length - 3 → its symbol - 257 */
static uint8_t zf_dist_sym[512]; /* distance - 1 < 256, else 256 + (distance - 1) >> 7 */
static int zf_sym_ready;

static void zf_sym_init(void) {
    if (__atomic_load_n(&zf_sym_ready, __ATOMIC_ACQUIRE)) return;
    for (int s = 0; s < 28; s++)
        for (int k = 0; k < 1 << zf_len_extra[s]; k++) zf_len_sym[zf_len_base[s] - 3 + k] = (uint8_t)s;
    zf_len_sym[255] = 28;
    for (int s = 0; s < 30; s++)
        for (int k = 0; k < 1 << zf_dist_extra[s]; k++) {
            int d = zf_dist_base[s] - 1 + k;
            if (d < 256) zf_dist_sym[d] = (uint8_t)s;
            else zf_dist_sym[256 + (d >> 7)] = (uint8_t)s;
        }
    __atomic_store_n(&zf_sym_ready, 1, __ATOMIC_RELEASE);
}

static inline unsigned zf_dsym(unsigned d) { return d <= 256 ? zf_dist_sym[d - 1] : zf_dist_sym[256 + ((d - 1) >> 7)]; }

static void zf_reserve(zf_out *z, size_t more) {
    if (z->cap - z->len >= more + 16) return;
    size_t cap = z->cap * 2;
    while (cap - z->len < more + 16) cap *= 2;
    uint8_t *o = (uint8_t *)realloc(z->out, cap);
    if (!o) mim_panic("compress: out of memory");
    z->out = o;
    z->cap = cap;
}

/* n ≤ 32 bits, lowest first (room reserved beforehand) */
static inline void zf_put(zf_out *z, uint32_t bits, unsigned n) {
    z->bb |= (uint64_t)bits << z->bc;
    z->bc += n;
    if (z->bc >= 32) {
        zf_store64(z->out + z->len, z->bb);
        z->len += 4;
        z->bb >>= 32;
        z->bc -= 32;
    }
}

static void zf_align(zf_out *z) {
    while (z->bc > 0) {
        z->out[z->len++] = (uint8_t)z->bb;
        z->bb >>= 8;
        z->bc = z->bc > 8 ? z->bc - 8 : 0;
    }
    z->bb = 0;
}

/* Huffman code lengths of at most `limit` bits for freq[0 … n): two queues
 * over the symbols sorted by frequency, then the lengths over the limit
 * brought back (zlib's and miniz's way: the Kraft sum kept whole). At least
 * two symbols get a code, as decoders expect. */
static void zf_lengths(const uint32_t *freq, int n, int limit, uint8_t *lens) {
    int sym[288], used = 0;
    uint32_t f[288];
    memset(lens, 0, (size_t)n);
    for (int s = 0; s < n; s++)
        if (freq[s]) sym[used++] = s;
    if (used < 2) {
        /* one code (or none): give two symbols a bit each */
        int a = used ? sym[0] : 0, b = a == 0 ? 1 : 0;
        lens[a] = lens[b] = 1;
        return;
    }
    /* sort by frequency (insertion sort is enough for ≤ 288, mostly in order
     * after a pass of shell gaps) */
    for (int gap = used / 2; gap > 0; gap /= 2)
        for (int i = gap; i < used; i++) {
            int x = sym[i];
            int j = i;
            while (j >= gap && (freq[sym[j - gap]] > freq[x] || (freq[sym[j - gap]] == freq[x] && sym[j - gap] > x))) {
                sym[j] = sym[j - gap];
                j -= gap;
            }
            sym[j] = x;
        }
    for (int i = 0; i < used; i++) f[i] = freq[sym[i]];
    /* the tree: leaves 0 … used-1, inner nodes after; parent links */
    uint32_t w[576];
    int parent[576];
    for (int i = 0; i < used; i++) w[i] = f[i];
    int leaf = 0, inner = used, made = used;
    for (int k = 0; k < used - 1; k++) {
        int pick[2];
        for (int t = 0; t < 2; t++) {
            if (leaf < used && (inner >= made || w[leaf] <= w[inner])) pick[t] = leaf++;
            else pick[t] = inner++;
        }
        w[made] = w[pick[0]] + w[pick[1]];
        parent[pick[0]] = parent[pick[1]] = made;
        made++;
    }
    /* depths from the root down (inner nodes are made after their children) */
    int depth[576];
    depth[made - 1] = 0;
    for (int i = made - 2; i >= 0; i--) depth[i] = depth[parent[i]] + 1;
    int count[300] = {0}, maxd = 0;
    for (int i = 0; i < used; i++) {
        count[depth[i]]++;
        if (depth[i] > maxd) maxd = depth[i];
    }
    if (maxd > limit) {
        for (int l = limit + 1; l <= maxd; l++) {
            count[limit] += count[l];
            count[l] = 0;
        }
        uint32_t total = 0;
        for (int l = 1; l <= limit; l++) total += (uint32_t)count[l] << (limit - l);
        while (total != 1u << limit) {
            count[limit]--;
            for (int l = limit - 1; l > 0; l--)
                if (count[l]) {
                    count[l]--;
                    count[l + 1] += 2;
                    break;
                }
            total--;
        }
    }
    /* the rarest symbols get the longest codes */
    int i = 0;
    for (int l = limit > maxd ? maxd : limit; l > 0; l--)
        for (int k = 0; k < count[l]; k++) lens[sym[i++]] = (uint8_t)l;
}

/* canonical codes for the lengths, reversed for the stream */
static void zf_codes_of(const uint8_t *lens, int n, uint16_t *codes) {
    int count[16] = {0};
    for (int s = 0; s < n; s++) count[lens[s]]++;
    count[0] = 0;
    unsigned next[16], code = 0;
    for (int l = 1; l <= 15; l++) {
        code = (code + (unsigned)count[l - 1]) << 1;
        next[l] = code;
    }
    for (int s = 0; s < n; s++) {
        int l = lens[s];
        if (!l) { codes[s] = 0; continue; }
        unsigned c = next[l]++, r = 0;
        for (int k = 0; k < l; k++) r |= (c >> k & 1) << (l - 1 - k);
        codes[s] = (uint16_t)r;
    }
}

/* the block's symbols with these codes */
static void zf_put_syms(zf_out *z, const uint8_t *ll, const uint16_t *lc, const uint8_t *dl, const uint16_t *dc) {
    for (unsigned i = 0; i < z->nsym; i++) {
        unsigned d = z->sd[i], v = z->sl[i];
        if (!d) {
            zf_put(z, lc[v], ll[v]);
            continue;
        }
        unsigned s = zf_len_sym[v];
        zf_put(z, lc[257 + s], ll[257 + s]);
        zf_put(z, v + 3 - zf_len_base[s], zf_len_extra[s]);
        unsigned ds = zf_dsym(d);
        zf_put(z, dc[ds], dl[ds]);
        zf_put(z, d - zf_dist_base[ds], zf_dist_extra[ds]);
    }
    zf_put(z, lc[256], ll[256]);
}

/* the stored blocks for data[0 … n) (n may be 0) */
static void zf_put_stored(zf_out *z, const uint8_t *data, size_t n, int last) {
    zf_reserve(z, n + 5 * (n / 65535 + 1) + 8);
    do {
        size_t k = n < 65535 ? n : 65535;
        zf_put(z, last && k == n ? 1 : 0, 3);
        zf_align(z);
        z->out[z->len++] = (uint8_t)k;
        z->out[z->len++] = (uint8_t)(k >> 8);
        z->out[z->len++] = (uint8_t)~k;
        z->out[z->len++] = (uint8_t)(~k >> 8);
        memcpy(z->out + z->len, data, k);
        z->len += k;
        data += k;
        n -= k;
    } while (n);
}

/* the block gathered, data[0 … n) its bytes: sent the cheapest way */
static void zf_block(zf_out *z, const uint8_t *data, size_t n, int last) {
    z->lf[256] = 1;
    uint8_t ll[286], dl[30], fl[288], fd[30];
    zf_lengths(z->lf, 286, 15, ll);
    zf_lengths(z->df, 30, 15, dl);
    int i = 0;
    for (; i < 144; i++) fl[i] = 8;
    for (; i < 256; i++) fl[i] = 9;
    for (; i < 280; i++) fl[i] = 7;
    for (; i < 288; i++) fl[i] = 8;
    memset(fd, 5, 30);
    /* the bits of the data either way (the extra bits are the same) */
    uint64_t dyn = 0, fix = 0, extra = 0;
    for (int s = 0; s < 286; s++) {
        dyn += (uint64_t)z->lf[s] * ll[s];
        fix += (uint64_t)z->lf[s] * fl[s];
        if (s >= 257) extra += (uint64_t)z->lf[s] * zf_len_extra[s - 257];
    }
    for (int s = 0; s < 30; s++) {
        dyn += (uint64_t)z->df[s] * dl[s];
        fix += (uint64_t)z->df[s] * 5;
        extra += (uint64_t)z->df[s] * zf_dist_extra[s];
    }
    /* the dynamic header: the lengths as runs (16: the last again, 17/18:
     * zeros) in the code-length code */
    int nlit = 286, ndist = 30;
    while (nlit > 257 && !ll[nlit - 1]) nlit--;
    while (ndist > 1 && !dl[ndist - 1]) ndist--;
    uint8_t all[316], rs[316], rx[316];
    memcpy(all, ll, (size_t)nlit);
    memcpy(all + nlit, dl, (size_t)ndist);
    int total = nlit + ndist, nr = 0;
    uint32_t cf[19] = {0};
    for (int k = 0; k < total;) {
        int v = all[k], run = 1;
        while (k + run < total && all[k + run] == v) run++;
        k += run;
        if (v == 0) {
            while (run >= 11) { int r = run > 138 ? 138 : run; rs[nr] = 18; rx[nr++] = (uint8_t)(r - 11); cf[18]++; run -= r; }
            if (run >= 3) { rs[nr] = 17; rx[nr++] = (uint8_t)(run - 3); cf[17]++; run = 0; }
        } else {
            rs[nr] = (uint8_t)v; rx[nr++] = 0; cf[v]++; run--;
            while (run >= 3) { int r = run > 6 ? 6 : run; rs[nr] = 16; rx[nr++] = (uint8_t)(r - 3); cf[16]++; run -= r; }
        }
        while (run-- > 0) { rs[nr] = (uint8_t)v; rx[nr++] = 0; cf[v]++; }
    }
    uint8_t cl[19];
    zf_lengths(cf, 19, 7, cl);
    int ncl = 19;
    while (ncl > 4 && !cl[zf_cl_order[ncl - 1]]) ncl--;
    uint64_t head = 5 + 5 + 4 + 3 * (uint64_t)ncl;
    for (int s = 0; s < 19; s++) head += (uint64_t)cf[s] * cl[s];
    head += 2 * cf[16] + 3 * cf[17] + 7 * cf[18];
    uint64_t dbits = 3 + head + dyn + extra, fbits = 3 + fix + extra;
    uint64_t sbits = (n + 5 * (n / 65535 + 1)) * 8 + 10;
    if (sbits <= dbits && sbits <= fbits) {
        zf_put_stored(z, data, n, last);
    } else if (fbits <= dbits) {
        zf_reserve(z, (size_t)(fbits / 8) + 16);
        uint16_t lc[288], dc[30];
        zf_codes_of(fl, 288, lc);
        zf_codes_of(fd, 30, dc);
        zf_put(z, (unsigned)last | 1u << 1, 3);
        zf_put_syms(z, fl, lc, fd, dc);
    } else {
        zf_reserve(z, (size_t)(dbits / 8) + 16);
        uint16_t lc[286], dc[30], cc[19];
        zf_codes_of(ll, 286, lc);
        zf_codes_of(dl, 30, dc);
        zf_codes_of(cl, 19, cc);
        zf_put(z, (unsigned)last | 2u << 1, 3);
        zf_put(z, (uint32_t)(nlit - 257), 5);
        zf_put(z, (uint32_t)(ndist - 1), 5);
        zf_put(z, (uint32_t)(ncl - 4), 4);
        for (int k = 0; k < ncl; k++) zf_put(z, cl[zf_cl_order[k]], 3);
        for (int k = 0; k < nr; k++) {
            zf_put(z, cc[rs[k]], cl[rs[k]]);
            if (rs[k] >= 16) zf_put(z, rx[k], rs[k] == 16 ? 2 : rs[k] == 17 ? 3 : 7);
        }
        zf_put_syms(z, ll, lc, dl, dc);
    }
    z->nsym = 0;
    memset(z->lf, 0, sizeof z->lf);
    memset(z->df, 0, sizeof z->df);
}

static inline uint32_t zf_hash(const uint8_t *p) {
    uint32_t v = (uint32_t)p[0] | (uint32_t)p[1] << 8 | (uint32_t)p[2] << 16;
    return (v * 0x9E3779B1u) >> (32 - ZF_HBITS);
}

static inline void zf_insert(zf_out *z, const uint8_t *data, size_t pos) {
    uint32_t h = zf_hash(data + pos);
    z->prev[pos & (ZF_WSIZE - 1)] = z->head[h];
    z->head[h] = (uint32_t)pos;
}

/* how far a and b agree, up to max */
static inline unsigned zf_agree(const uint8_t *a, const uint8_t *b, unsigned max) {
    unsigned l = 0;
    while (l + 8 <= max) {
        uint64_t x = zf_load64(a + l) ^ zf_load64(b + l);
        if (x) return l + ((unsigned)__builtin_ctzll(x) >> 3);
        l += 8;
    }
    while (l < max && a[l] == b[l]) l++;
    return l;
}

/* The longest match for pos along its chain (pos already inserted, so the
 * chain starts at prev[pos]); better than `best` to count. */
static inline unsigned zf_longest(zf_out *z, const uint8_t *data, size_t n, size_t pos, unsigned best, unsigned *dist, unsigned chain, unsigned nice) {
    size_t avail = n - pos;
    unsigned max = avail < 258 ? (unsigned)avail : 258;
    if (nice > max) nice = max;
    if (best >= max) return 0;
    const uint8_t *here = data + pos;
    uint32_t cand = z->prev[pos & (ZF_WSIZE - 1)];
    uint32_t last = 0, found = 0;
    /* a candidate must agree on the first two bytes and on the two that
     * would make it longer than the best so far */
    uint16_t start2, end2, t2;
    memcpy(&start2, here, 2);
    memcpy(&end2, here + best - 1, 2);
    while (chain--) {
        uint32_t d = (uint32_t)pos - cand;
        if (d - 1 >= ZF_WSIZE || d <= last) break;
        last = d;
        const uint8_t *there = here - d;
        memcpy(&t2, there + best - 1, 2);
        if (t2 == end2) {
            memcpy(&t2, there, 2);
            if (t2 == start2) {
                unsigned l = zf_agree(here, there, max);
                if (l > best) {
                    best = l;
                    found = d;
                    if (l >= nice) break;
                    memcpy(&end2, here + best - 1, 2);
                }
            }
        }
        cand = z->prev[cand & (ZF_WSIZE - 1)];
    }
    *dist = found;
    return found ? best : 0;
}

static inline void zf_lit(zf_out *z, uint8_t b) {
    z->sd[z->nsym] = 0;
    z->sl[z->nsym++] = b;
    z->lf[b]++;
}

static inline void zf_match(zf_out *z, unsigned len, unsigned dist) {
    z->sd[z->nsym] = (uint16_t)dist;
    z->sl[z->nsym++] = (uint8_t)(len - 3);
    z->lf[257 + zf_len_sym[len - 3]]++;
    z->df[zf_dsym(dist)]++;
}

/* raw DEFLATE of data[0 … n) at `level` into z->out */
static void zf_deflate(zf_out *z, const uint8_t *data, size_t n, int level) {
    zf_sym_init();
    if (level == 0) {
        zf_put_stored(z, data, n, 1);
        zf_align(z);
        return;
    }
    unsigned good = zf_levels[level][0], lazy = zf_levels[level][1], nice = zf_levels[level][2], chain = zf_levels[level][3];
    memset(z->head, 0, sizeof z->head);
    memset(z->prev, 0, sizeof z->prev);
    memset(z->lf, 0, sizeof z->lf);
    memset(z->df, 0, sizeof z->df);
    z->nsym = 0;
    size_t start = 0, pos = 0;
    /* positions from which three bytes can be hashed */
    size_t hashable = n >= 3 ? n - 2 : 0;
    if (level <= 3) {
        while (pos < n) {
            unsigned len = 0, dist = 0;
            if (pos < hashable) {
                zf_insert(z, data, pos);
                len = zf_longest(z, data, n, pos, 2, &dist, chain, nice);
            }
            if (len >= 3) {
                zf_match(z, len, dist);
                size_t end = pos + len;
                if (len <= lazy)
                    for (size_t q = pos + 1; q < end && q < hashable; q++) zf_insert(z, data, q);
                pos = end;
            } else {
                zf_lit(z, data[pos]);
                pos++;
            }
            if (z->nsym >= ZF_SYMS - 1) {
                zf_block(z, data + start, pos - start, 0);
                start = pos;
            }
        }
    } else {
        /* lazy: a match found at pos is sent only if the one at pos + 1 is
         * not longer */
        unsigned plen = 0, pdist = 0;
        int pending = 0;
        while (pos < n) {
            unsigned len = 0, dist = 0;
            if (pos < hashable) {
                zf_insert(z, data, pos);
                if (plen < lazy) {
                    unsigned ch = plen >= good ? chain >> 2 : chain;
                    len = zf_longest(z, data, n, pos, plen > 2 ? plen : 2, &dist, ch, nice);
                    if (len == 3 && dist > 4096) len = 0;
                }
            }
            if (plen >= 3 && len <= plen) {
                /* the match from pos - 1 */
                zf_match(z, plen, pdist);
                size_t end = pos - 1 + plen;
                for (size_t q = pos + 1; q < end && q < hashable; q++) zf_insert(z, data, q);
                pos = end;
                plen = 0;
                pending = 0;
            } else {
                if (pending) zf_lit(z, data[pos - 1]);
                pending = 1;
                plen = len;
                pdist = dist;
                pos++;
            }
            if (z->nsym >= ZF_SYMS - 1) {
                /* (a pending byte belongs to the next block) */
                size_t upto = pending ? pos - 1 : pos;
                zf_block(z, data + start, upto - start, 0);
                start = upto;
            }
        }
        if (pending) zf_lit(z, data[n - 1]);
    }
    zf_block(z, data + start, n - start, 1);
    zf_align(z);
}

/* ==== the module's functions =============================================== */

static zf_out *zf_out_new(size_t n) {
    zf_out *z = (zf_out *)malloc(sizeof(zf_out));
    if (!z) mim_panic("compress: out of memory");
    z->cap = n + n / 8 + 64;
    z->out = (uint8_t *)malloc(z->cap);
    if (!z->out) mim_panic("compress: out of memory");
    z->len = 0;
    z->bb = 0;
    z->bc = 0;
    z->nsym = 0;
    return z;
}

/* compress::deflate / zlib / gzip: wrap 0 raw, 1 zlib, 2 gzip */
mim_val *mim_std_compress_zip_out(mim_val *data, mim_val *level_v, mim_val *wrap_v) {
    static const char *names[3] = {"compress::deflate", "compress::zlib", "compress::gzip"};
    int64_t wrap = int_arg(wrap_v, "compress::deflate");
    if (wrap < 0 || wrap > 2) wrap = 0;
    need_bytes(data, names[wrap]);
    int64_t level = int_arg(level_v, names[wrap]);
    if (level < 0 || level > 9) {
        char buf[128];
        snprintf(buf, sizeof buf, "%s: level %lld is not one of 0 … 9", names[wrap], (long long)level);
        mim_panic(buf);
    }
    const uint8_t *in = data->len ? (const uint8_t *)data->data : (const uint8_t *)"";
    size_t n = (size_t)data->len;
    zf_out *z = zf_out_new(n);
    if (wrap == 1) {
        /* CMF: deflate, 32 KB window; FLG: the level's class, a check */
        unsigned flevel = level < 2 ? 0 : level < 6 ? 1 : level == 6 ? 2 : 3;
        unsigned h = 0x78 << 8 | flevel << 6;
        h += 31 - h % 31;
        z->out[z->len++] = (uint8_t)(h >> 8);
        z->out[z->len++] = (uint8_t)h;
    } else if (wrap == 2) {
        static const uint8_t gz[10] = {0x1f, 0x8b, 8, 0, 0, 0, 0, 0, 0, 255};
        memcpy(z->out, gz, 10);
        z->out[8] = level == 9 ? 2 : level == 1 ? 4 : 0;
        z->len = 10;
    }
    zf_deflate(z, in, n, (int)level);
    zf_reserve(z, 8);
    if (wrap == 1) {
        uint32_t a = zf_adler32(1, in, n);
        for (int k = 3; k >= 0; k--) z->out[z->len++] = (uint8_t)(a >> (8 * k));
    } else if (wrap == 2) {
        uint32_t c = zf_crc32(0, in, n), sz = (uint32_t)n;
        for (int k = 0; k < 4; k++) z->out[z->len++] = (uint8_t)(c >> (8 * k));
        for (int k = 0; k < 4; k++) z->out[z->len++] = (uint8_t)(sz >> (8 * k));
    }
    mim_val *r = bytes_n(z->out, (int64_t)z->len);
    free(z->out);
    free(z);
    return r;
}

static uint32_t zf_be32(const uint8_t *p) { return (uint32_t)p[0] << 24 | (uint32_t)p[1] << 16 | (uint32_t)p[2] << 8 | p[3]; }
static uint32_t zf_le32(const uint8_t *p) { return (uint32_t)p[3] << 24 | (uint32_t)p[2] << 16 | (uint32_t)p[1] << 8 | p[0]; }

static mim_val *zf_fail(zf_in *s, const char *fn, const char *what) {
    char buf[200];
    snprintf(buf, sizeof buf, "%s: %s", fn, what);
    free(s->out);
    free(s);
    return err_of(buf);
}

/* a gzip member's header: its length, or 0 with *err */
static size_t zf_gz_header(const uint8_t *p, size_t n, const char **err) {
    if (n < 2 || p[0] != 0x1f || p[1] != 0x8b) { *err = "not gzip data (no 1f 8b at its start)"; return 0; }
    if (n < 10) { *err = "the data ends early"; return 0; }
    if (p[2] != 8) { *err = "a compression method other than deflate"; return 0; }
    unsigned flg = p[3];
    if (flg & 0xE0) { *err = "reserved header flags set"; return 0; }
    size_t at = 10;
    if (flg & 4) { /* FEXTRA */
        if (n - at < 2) { *err = "the data ends early"; return 0; }
        size_t x = p[at] | (size_t)p[at + 1] << 8;
        at += 2;
        if (n - at < x) { *err = "the data ends early"; return 0; }
        at += x;
    }
    for (unsigned f = 8; f <= 16; f += 8) /* FNAME, FCOMMENT: ended by 0 */
        if (flg & f) {
            while (at < n && p[at]) at++;
            if (at >= n) { *err = "the data ends early"; return 0; }
            at++;
        }
    if (flg & 2) { /* FHCRC: the CRC-32's low 16 bits of the header */
        if (n - at < 2) { *err = "the data ends early"; return 0; }
        unsigned want = p[at] | p[at + 1] << 8;
        if ((zf_crc32(0, p, at) & 0xFFFF) != want) { *err = "the header's checksum does not match"; return 0; }
        at += 2;
    }
    return at;
}

/* compress::inflate / unzlib / gunzip: wrap 0 raw, 1 zlib, 2 gzip */
mim_val *mim_std_compress_zip_in(mim_val *data, mim_val *wrap_v) {
    static const char *names[3] = {"compress::inflate", "compress::unzlib", "compress::gunzip"};
    int64_t wrap = int_arg(wrap_v, "compress::inflate");
    if (wrap < 0 || wrap > 2) wrap = 0;
    const char *fn = names[wrap];
    need_bytes(data, fn);
    const uint8_t *in = data->len ? (const uint8_t *)data->data : (const uint8_t *)"";
    size_t n = (size_t)data->len, used = 0;
    zf_in *s = (zf_in *)malloc(sizeof(zf_in));
    if (!s) mim_panic("compress: out of memory");
    s->out = NULL;
    if (wrap == 0) {
        if (!zf_inflate(s, in, n, n * 4, &used)) return zf_fail(s, fn, s->err);
        if (used != n) {
            char what[96];
            snprintf(what, sizeof what, "%lld byte%s after the end of the data", (long long)(n - used), n - used == 1 ? "" : "s");
            return zf_fail(s, fn, what);
        }
    } else if (wrap == 1) {
        if (n < 2) return zf_fail(s, fn, "the data ends early");
        unsigned cmf = in[0], flg = in[1];
        if ((cmf << 8 | flg) % 31) return zf_fail(s, fn, "not zlib data (its header's check fails)");
        if ((cmf & 15) != 8) return zf_fail(s, fn, "a compression method other than deflate");
        if (cmf >> 4 > 7) return zf_fail(s, fn, "a window larger than 32 KB");
        if (flg & 0x20) return zf_fail(s, fn, "a preset dictionary, which is not supported");
        if (!zf_inflate(s, in + 2, n - 2, n * 4, &used)) return zf_fail(s, fn, s->err);
        used += 2;
        if (n - used < 4) return zf_fail(s, fn, "the data ends early");
        if (zf_be32(in + used) != zf_adler32(1, s->out, s->len)) return zf_fail(s, fn, "the Adler-32 checksum does not match");
        used += 4;
        if (used != n) {
            char what[96];
            snprintf(what, sizeof what, "%lld byte%s after the end of the data", (long long)(n - used), n - used == 1 ? "" : "s");
            return zf_fail(s, fn, what);
        }
    } else {
        /* one or more members, their outputs one after another */
        uint8_t *all = NULL;
        size_t alen = 0;
        size_t at = 0;
        do {
            const char *err = 0;
            size_t h = zf_gz_header(in + at, n - at, &err);
            if (!h) { free(all); return zf_fail(s, fn, err); }
            at += h;
            /* the size the trailer gives, as a first guess at the output's */
            size_t hint = n - at >= 8 ? zf_le32(in + n - 4) : 0;
            if (hint > (n - at) * 1032 + 64) hint = 0;
            if (!zf_inflate(s, in + at, n - at, hint ? hint : (n - at) * 4, &used)) { free(all); return zf_fail(s, fn, s->err); }
            at += used;
            if (n - at < 8) { free(all); return zf_fail(s, fn, "the data ends early"); }
            if (zf_le32(in + at) != zf_crc32(0, s->out, s->len)) { free(all); return zf_fail(s, fn, "the CRC-32 checksum does not match"); }
            if (zf_le32(in + at + 4) != (uint32_t)s->len) { free(all); return zf_fail(s, fn, "the length in the trailer does not match"); }
            at += 8;
            if (at == n && !all) break;
            uint8_t *a = (uint8_t *)realloc(all, alen + s->len + 1);
            if (!a) mim_panic("compress: out of memory");
            all = a;
            memcpy(all + alen, s->out, s->len);
            alen += s->len;
        } while (at < n);
        if (all) {
            free(s->out);
            s->out = all;
            s->len = alen;
        }
    }
    mim_val *r = bytes_n(s->out, (int64_t)s->len);
    free(s->out);
    free(s);
    return ok_of(r);
}

/* hash::crc32 (which 0) and hash::adler32 (which 1): the sums above */
mim_val *mim_std_hash_sum_c(mim_val *data, mim_val *which) {
    int64_t w = int_arg(which, "hash::crc32");
    need_bytes(data, w ? "hash::adler32" : "hash::crc32");
    const uint8_t *p = data->len ? (const uint8_t *)data->data : (const uint8_t *)"";
    return mim_int(w ? zf_adler32(1, p, (size_t)data->len) : zf_crc32(0, p, (size_t)data->len));
}

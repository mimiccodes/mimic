/* Mimic's standard-library intrinsics: strings, lists and maps.
 *
 * Declared in the prelude as `extern "mimic" { fn split(s: str, sep: str) -> [str] }`;
 * the compiler calls `mim_std_<name>`. Every function borrows its arguments
 * and returns an owned value. Compiled as part of mimic_rt.c (it uses the
 * allocator, formatting and kernels directly). */

/* ==== helpers ============================================================== */

static int is_str(const mim_val *v) { return v && v->dtype == MIM_CHAR && v->rank == 1; }

static const char *str_arg(const mim_val *v, const char *fn) {
    if (!is_str(v)) {
        char buf[160];
        snprintf(buf, sizeof buf, "%s: expected a str, found %s", fn, dtname(v));
        mim_panic(buf);
    }
    return (const char *)v->data;
}

static int64_t int_arg(mim_val *v, const char *fn) {
    if (!v || v->rank != 0 || (v->dtype != MIM_I64 && v->dtype != MIM_BOOL)) {
        char buf[160];
        snprintf(buf, sizeof buf, "%s: expected an integer, found %s", fn, dtname(v));
        mim_panic(buf);
    }
    return geti(v, 0);
}

/* A list from owned values, which it takes over (no retain/release pairs):
 * numbers become a numeric vector, as in an array literal. */
static mim_val *list_take(int64_t n, mim_val **xs) {
    /* one handle makes a list of handles: a first one settles it without
     * reading the rest (a list of records: no pass over all of them) */
    int boxed = n > 0 && (xs[0]->rank != 0 || IS_HANDLES(xs[0])), dt = -1;
    for (int64_t k = 0; k < n && !boxed; k++) {
        if (xs[k]->rank != 0 || IS_HANDLES(xs[k])) boxed = 1;
        else dt = dt == -1 ? xs[k]->dtype : join_dtype(dt, xs[k]->dtype);
    }
    if (!boxed) {
        mim_val *l = mim_array_lit(n, xs);
        for (int64_t k = 0; k < n; k++) mim_release(xs[k]);
        return l;
    }
    mim_val *v = alloc(MIM_BOXED, 1, n);
    memcpy(v->data, xs, sizeof(mim_val *) * (size_t)n);
    return v;
}

/* ==== strings ============================================================== */

static mim_val *ascii1(unsigned char c); /* (mimic_own.c) */
static mim_val **g_ascii1; /* its table (mimic_own.c) */

static int64_t find_bytes(const char *a, int64_t n, const char *b, int64_t m, int64_t from);

mim_val *mim_std_split(mim_val *s, mim_val *sep) {
    const char *a = str_arg(s, "split"), *d = str_arg(sep, "split");
    int64_t n = s->len, m = sep->len;
    int64_t cap = 8, k = 0;
    mim_val **parts = (mim_val **)malloc(sizeof(mim_val *) * (size_t)cap);
    int64_t start = 0;
    /* a separator: from one place of it to the next (find_bytes) */
    if (m > 0) {
        for (;;) {
            int64_t j = find_bytes(a, n, d, m, start);
            if (k == cap) parts = (mim_val **)realloc(parts, sizeof(mim_val *) * (size_t)(cap *= 2));
            parts[k++] = mim_str(a + start, (j < 0 ? n : j) - start);
            if (j < 0) break;
            start = j + m;
        }
        mim_val *r = list_take(k, parts);
        free(parts);
        return r;
    }
    for (int64_t i = 0; i <= n; i++) {
        int at_sep = m > 0 && i + m <= n && memcmp(a + i, d, (size_t)m) == 0;
        int one_char = m == 0 && i < n; /* split(s, "") → characters (bytes of UTF-8 kept together) */
        if (one_char) {
            int64_t len = 1;
            unsigned char c = (unsigned char)a[i];
            if (c >= 0xF0) len = 4; else if (c >= 0xE0) len = 3; else if (c >= 0xC0) len = 2;
            if (i + len > n) len = n - i;
            if (k == cap) parts = (mim_val **)realloc(parts, sizeof(mim_val *) * (size_t)(cap *= 2));
            parts[k++] = len == 1 && c < 0x80 ? ascii1(c) : mim_str(a + i, len);
            i += len - 1;
            continue;
        }
        if (m == 0) break;
        if (at_sep || i == n) {
            if (k == cap) parts = (mim_val **)realloc(parts, sizeof(mim_val *) * (size_t)(cap *= 2));
            parts[k++] = mim_str(a + start, i - start);
            if (at_sep) {
                i += m - 1;
                start = i + 1;
            }
        }
    }
    mim_val *r = k == 0 ? alloc(MIM_BOXED, 1, 0) : list_take(k, parts);
    free(parts);
    return r;
}

/* chars(s): its characters (the bytes of one UTF-8 character kept
 * together, as split(s, "") does), counted first, then written straight
 * into a list of that length: no list of parts grown and copied */
mim_val *mim_std_chars(mim_val *s) {
    const unsigned char *a = (const unsigned char *)str_arg(s, "chars");
    int64_t n = s->len, k = 0;
    for (int64_t i = 0; i < n; k++) {
        unsigned char c = a[i];
        int64_t len = c >= 0xF0 ? 4 : c >= 0xE0 ? 3 : c >= 0xC0 ? 2 : 1;
        i += len > n - i ? n - i : len;
    }
    mim_val *r = alloc(MIM_BOXED, 1, k);
    mim_val **out = (mim_val **)r->data;
    /* (the shared one-letter strings: the table read once, not per letter) */
    mim_val **t = n ? (ascii1(a[0] & 0x7F), __atomic_load_n(&g_ascii1, __ATOMIC_ACQUIRE)) : NULL;
    for (int64_t i = 0, j = 0; i < n; j++) {
        unsigned char c = a[i];
        if (c < 0x80) {
            mim_val *v = t ? __atomic_load_n(&t[c], __ATOMIC_ACQUIRE) : NULL;
            out[j] = v ? v : ascii1(c);
            i++;
            continue;
        }
        int64_t len = c >= 0xF0 ? 4 : c >= 0xE0 ? 3 : c >= 0xC0 ? 2 : 1;
        if (len > n - i) len = n - i;
        out[j] = mim_str((const char *)a + i, len);
        i += len;
    }
    return r;
}

/* lines(s): split at "\n" (a "\r" before it is dropped too); a final newline
 * ends the last line instead of starting an empty one */
mim_val *mim_std_lines(mim_val *s) {
    const char *p = str_arg(s, "lines");
    int64_t n = s->len, count = 0;
    if (n > 0 && p[n - 1] == '\n') n--;
    if (n == 0 && s->len == 0) return alloc(MIM_BOXED, 1, 0);
    for (int64_t i = 0; i < n; i++) count += p[i] == '\n';
    count++;
    mim_val **tmp = (mim_val **)malloc(sizeof(mim_val *) * (size_t)count);
    int64_t start = 0, k = 0;
    /* each line found with memchr, and the list takes the texts over (no
     * count raised for the list and lowered again for this) */
    while (k < count) {
        const char *nl = start < n ? memchr(p + start, '\n', (size_t)(n - start)) : NULL;
        int64_t i = nl ? nl - p : n;
        int64_t end = i;
        if (end > start && p[end - 1] == '\r') end--;
        tmp[k++] = mim_str(p + start, end - start);
        start = i + 1;
    }
    mim_val *r = list_take(count, tmp);
    free(tmp);
    return r;
}

static mim_val *grow_owned(mim_val *xs, int64_t n);

/* join(chars(s) ¨ f, sep) in one pass (the compiled loop, codegen's
 * chars_map_join): no list of one-letter strings made, none joined. */

/* the character at byte i of s (a shared one-letter string for ASCII; the
 * caller releases it) and, in *next, the byte the next one starts at.
 * (s is text: the compiler checked its type) */
mim_val *mim_char_at_byte(mim_val *s, int64_t i, int64_t *next) {
    const unsigned char *a = (const unsigned char *)s->data;
    unsigned char c = a[i];
    if (c < 0x80) {
        *next = i + 1;
        return ascii1(c);
    }
    int64_t n = s->len, len = c >= 0xF0 ? 4 : c >= 0xE0 ? 3 : c >= 0xC0 ? 2 : 1;
    if (i + len > n) len = n - i;
    *next = i + len;
    return mim_str((const char *)a + i, len);
}

/* the room a text held once has for payload bytes, in place (0: ask
 * grow_owned): its pool block's, or what growing it recorded */
static inline size_t text_room(const mim_val *v) {
    if (v->desc) return (size_t)(uintptr_t)v->desc;
    size_t used = payload_bytes(MIM_CHAR, v->len);
    int c = class_of(MIM_CHAR, used);
    return c < SIZE_CLASSES ? class_bytes[c] : 0;
}

static inline void copy_short(char *to, const char *from, int64_t m) {
    if (m <= 8)
        for (int64_t j = 0; j < m; j++) to[j] = from[j];
    else
        memcpy(to, from, (size_t)m);
}

/* the text acc (owned, held once, made by the loop) with sep (unless
 * first) and part (lent) appended, in place. (Both text: the compiler
 * checked their types) */
mim_val *mim_text_join_add(mim_val *acc, mim_val *part, mim_val *sep, int32_t first) {
    int64_t n = acc->len, k = first ? 0 : sep->len, m = part->len;
    int64_t total = n + k + m;
    if (payload_bytes(MIM_CHAR, total) <= text_room(acc)) {
        acc->len = total;
        acc->data[total] = 0;
    } else {
        acc = grow_owned(acc, total);
    }
    copy_short((char *)acc->data + n, (const char *)sep->data, k);
    copy_short((char *)acc->data + n + k, (const char *)part->data, m);
    return acc;
}

/* mim_text_join_add of char_of(c): sep (unless first), then the
 * character. An ASCII one is its byte written at once (`join(⍳ n ¨ (j =>
 * char_of(…)), "")`: a word made a letter at a time); any other goes
 * through its text. */
mim_val *mim_char_of_i64(int64_t c);
mim_val *mim_text_join_char(mim_val *acc, int64_t c, mim_val *sep, int32_t first) {
    if (c >= 0 && c < 0x80) {
        int64_t n = acc->len, k = first ? 0 : sep->len, total = n + k + 1;
        if (payload_bytes(MIM_CHAR, total) <= text_room(acc)) {
            acc->len = total;
            acc->data[total] = 0;
        } else {
            acc = grow_owned(acc, total);
        }
        copy_short((char *)acc->data + n, (const char *)sep->data, k);
        acc->data[n + k] = (char)c;
        return acc;
    }
    mim_val *b = mim_char_of_i64(c);
    acc = mim_text_join_add(acc, b, sep, first);
    mim_release(b);
    return acc;
}

/* mim_text_join_add of the decimal digits of x (`"{k}"` in a join's
 * body), no text made for them */
mim_val *mim_text_join_i64(mim_val *acc, int64_t x, mim_val *sep, int32_t first) {
    char buf[24];
    int64_t m = (int64_t)fmt_i64(buf, x);
    int64_t n = acc->len, k = first ? 0 : sep->len, total = n + k + m;
    if (payload_bytes(MIM_CHAR, total) <= text_room(acc)) {
        acc->len = total;
        acc->data[total] = 0;
    } else {
        acc = grow_owned(acc, total);
    }
    copy_short((char *)acc->data + n, (const char *)sep->data, k);
    copy_short((char *)acc->data + n + k, buf, m);
    return acc;
}

/* mim_text_join_add of piece, then of the texts tab holds for the ASCII
 * characters of src from byte i + 1 on, as long as it holds them: a run of
 * characters appended in one call (`caesar`: 10 million, one call each
 * before). *next: the byte it stopped at (non-ASCII, a character not asked
 * yet, or the end). */
mim_val *mim_text_join_run(mim_val *acc, mim_val *piece, mim_val *src, int64_t i, mim_val **tab, mim_val *sep, int32_t first, int64_t *next) {
    acc = mim_text_join_add(acc, piece, sep, first);
    const unsigned char *a = (const unsigned char *)src->data;
    const char *d = (const char *)sep->data;
    int64_t n = src->len, k = sep->len;
    size_t room = text_room(acc);
    int64_t len = acc->len;
    char *out = (char *)acc->data;
    i++;
    /* a long run with no separator: the one-byte texts tab holds put in
     * a table of bytes, and the run copied through it with room made for
     * all of it once (caesar's letters: one load per byte, where each
     * went through its text) */
    if (k == 0 && n - i > 256) {
        unsigned char map[128], one[128];
        for (int c = 0; c < 128; c++) {
            mim_val *p = tab[c];
            one[c] = p && p->len == 1;
            map[c] = one[c] ? (unsigned char)p->data[0] : 0;
        }
        if (payload_bytes(MIM_CHAR, len + (n - i)) > room) {
            acc->len = len;
            acc = grow_owned(acc, len + (n - i));
            room = text_room(acc);
            out = (char *)acc->data;
        }
        unsigned char *o = (unsigned char *)out + len;
        int64_t start = i;
        while (i < n) {
            unsigned char c = a[i];
            if (c >= 0x80 || !one[c]) break;
            o[i - start] = map[c];
            i++;
        }
        len += i - start;
    }
    for (; i < n; i++) {
        unsigned char c = a[i];
        mim_val *p = c < 0x80 ? tab[c] : NULL;
        if (!p) break;
        int64_t m = p->len, total = len + k + m;
        /* (the room for the terminator too) */
        if (payload_bytes(MIM_CHAR, total) > room) {
            acc->len = len;
            acc = grow_owned(acc, total);
            room = text_room(acc);
            out = (char *)acc->data;
        }
        if (k == 0 && m == 1) {
            out[len] = p->data[0];
        } else {
            copy_short(out + len, d, k);
            copy_short(out + len + k, (const char *)p->data, m);
        }
        len = total;
    }
    acc->len = len;
    out[len] = 0;
    *next = i;
    return acc;
}

/* releases the values of xs[0..n) (empty ones skipped): the texts a pure
 * function gave the ASCII characters, at the end of the loop */
void mim_release_all_of(mim_val **xs, int64_t n) {
    for (int64_t i = 0; i < n; i++)
        if (xs[i]) mim_release(xs[i]);
}

mim_val *mim_std_join(mim_val *xs, mim_val *sep) {
    const char *d = str_arg(sep, "join");
    need(xs, "join");
    if (is_str(xs)) {
        mim_retain(xs);
        return xs;
    }
    if (xs->rank == 0 || (xs->dtype != MIM_BOXED && xs->len > 0)) mim_panic("join: expected a list of str");
    /* the length first (each element checked), then the string written
     * once: no buffer grown and copied again (a word of a few letters,
     * joined millions of times) */
    mim_val **h = (mim_val **)xs->data;
    int64_t n = xs->len, total = n > 0 ? (n - 1) * sep->len : 0;
    for (int64_t i = 0; i < n; i++) {
        /* (checked here; str_arg, a call, only to say what it found) */
        if (!is_str(h[i])) (void)str_arg(h[i], "join");
        total += h[i]->len;
    }
    mim_val *r = alloc(MIM_CHAR, 1, total);
    char *o = (char *)r->data;
    for (int64_t i = 0; i < n; i++) {
        if (i && sep->len) {
            memcpy(o, d, (size_t)sep->len);
            o += sep->len;
        }
        /* (a letter copied here: a call of memcpy for each of 10 million
         * letters was most of the join. Longer pieces by memcpy: a byte
         * loop over words of 3-7 letters was 6% slower on Linux) */
        int64_t m = h[i]->len;
        if (m == 1) *o = (char)h[i]->data[0];
        else memcpy(o, h[i]->data, (size_t)m);
        o += m;
    }
    return r;
}

static int is_space(char c) { return c == ' ' || c == '\t' || c == '\n' || c == '\r' || c == '\v' || c == '\f'; }

static mim_val *trim_impl(mim_val *s, int left, int right) {
    const char *a = str_arg(s, "trim");
    int64_t lo = 0, hi = s->len;
    while (left && lo < hi && is_space(a[lo])) lo++;
    while (right && hi > lo && is_space(a[hi - 1])) hi--;
    return mim_str(a + lo, hi - lo);
}

mim_val *mim_std_trim(mim_val *s) { return trim_impl(s, 1, 1); }
mim_val *mim_std_trim_start(mim_val *s) { return trim_impl(s, 1, 0); }
mim_val *mim_std_trim_end(mim_val *s) { return trim_impl(s, 0, 1); }

/* The first place of b (m bytes) in a (n bytes) from `from`, or -1: memchr
 * to the next place the first byte matches (vectorised by the C library),
 * then the rest compared there (a memcmp at every position measured 23% of
 * `url`, which splits short texts at short separators) */
static int64_t find_bytes(const char *a, int64_t n, const char *b, int64_t m, int64_t from) {
    if (m == 0) return from <= n ? from : -1;
    if (from < 0 || m > n - from) return -1;
    const char *p = a + from, *last = a + n - m;
    while (p <= last) {
        const char *q = (const char *)memchr(p, (unsigned char)b[0], (size_t)(last - p + 1));
        if (!q) return -1;
        if (m == 1 || memcmp(q + 1, b + 1, (size_t)(m - 1)) == 0) return (int64_t)(q - a);
        p = q + 1;
    }
    return -1;
}

static int vals_equal(const mim_val *a, const mim_val *b);

/* contains(text, part) for strings; contains(list, x) for lists */
mim_val *mim_std_contains(mim_val *hay, mim_val *needle) {
    need(hay, "contains");
    if (is_str(hay) && is_str(needle)) return mim_bool(find_bytes((const char *)hay->data, hay->len, (const char *)needle->data, needle->len, 0) >= 0);
    if (hay->rank == 0) mim_panic("contains: expected a str or a list");
    for (int64_t i = 0; i < hay->len; i++) {
        mim_val *e = scalar_at(hay, i);
        int eq = vals_equal(e, needle);
        mim_release(e);
        if (eq) return mim_bool(1);
    }
    return mim_bool(0);
}

mim_val *mim_std_starts_with(mim_val *s, mim_val *p) {
    str_arg(s, "starts_with");
    str_arg(p, "starts_with");
    return mim_bool(p->len <= s->len && memcmp(s->data, p->data, (size_t)p->len) == 0);
}

mim_val *mim_std_ends_with(mim_val *s, mim_val *p) {
    str_arg(s, "ends_with");
    str_arg(p, "ends_with");
    return mim_bool(p->len <= s->len && memcmp((char *)s->data + s->len - p->len, p->data, (size_t)p->len) == 0);
}

/* byte index of the first occurrence, or -1 (the prelude's `find` wraps it in Option) */
mim_val *mim_std_find_index(mim_val *s, mim_val *p) {
    str_arg(s, "find");
    str_arg(p, "find");
    return mim_int(find_bytes((const char *)s->data, s->len, (const char *)p->data, p->len, 0));
}

/* ==== text views (codegen view.rs) ==========================================
 * A text as its bytes and length, no value: what `find`, `slice` and
 * `parse_int` do over one, exactly as the versions over values do (the same
 * positions, edges and numbers). */

int64_t mim_view_find(const char *a, int64_t n, const char *b, int64_t m) {
    return find_bytes(a, n, b, m, 0);
}

/* the first k bytes of two views compared (memcmp with a 64-bit count, the
 * same on every target, wasm32's 32-bit size_t included) */
int32_t mim_view_cmp(const char *a, const char *b, int64_t k) {
    return k > 0 ? (int32_t)memcmp(a, b, (size_t)k) : 0;
}

/* slice(text, i, j) of a view (as mim_std_slice): its length, the index of
 * its first byte in *from */
int64_t mim_view_slice(const char *a, int64_t n, int64_t i, int64_t j, int64_t *from) {
    if (i < 0) i += n;
    if (j < 0) j += n;
    i = i < 0 ? 0 : i > n ? n : i;
    j = j < 0 ? 0 : j > n ? n : j;
    while (i > 0 && i < n && ((unsigned char)a[i] & 0xC0) == 0x80) i--;
    while (j < n && j > 0 && ((unsigned char)a[j] & 0xC0) == 0x80) j++;
    *from = i;
    return j > i ? j - i : 0;
}

/* parse_int(text) of a view: 1 and the number in *out, or 0 (as strtoll
 * reads it for is_int/to_int: blanks first, a sign, decimal digits to the
 * end, nothing past the range of i64) */
int32_t mim_view_parse_int(const char *a, int64_t n, int64_t *out) {
    int64_t i = 0;
    while (i < n && (a[i] == ' ' || (a[i] >= '\t' && a[i] <= '\r'))) i++;
    int neg = 0;
    if (i < n && (a[i] == '+' || a[i] == '-')) neg = a[i++] == '-';
    if (i >= n) return 0;
    uint64_t lim = neg ? (uint64_t)INT64_MAX + 1 : (uint64_t)INT64_MAX, x = 0;
    for (; i < n; i++) {
        unsigned d = (unsigned)((unsigned char)a[i] - '0');
        if (d > 9 || x > (lim - d) / 10) return 0;
        x = x * 10 + d;
    }
    *out = neg ? (int64_t)(0 - x) : (int64_t)x;
    return 1;
}

mim_val *mim_std_replace(mim_val *s, mim_val *from, mim_val *to) {
    const char *a = str_arg(s, "replace"), *f = str_arg(from, "replace"), *t = str_arg(to, "replace");
    if (from->len == 0) {
        mim_retain(s);
        return s;
    }
    sbuf b = {0};
    int64_t i = 0;
    for (;;) {
        int64_t j = find_bytes(a, s->len, f, from->len, i);
        if (j < 0) break;
        sb_put(&b, a + i, (size_t)(j - i));
        sb_put(&b, t, (size_t)to->len);
        i = j + from->len;
    }
    sb_put(&b, a + i, (size_t)(s->len - i));
    mim_val *r = mim_str(b.p, (int64_t)b.n);
    free(b.p);
    return r;
}

static mim_val *map_bytes(mim_val *s, int upper, const char *fn) {
    const char *a = str_arg(s, fn);
    mim_val *r = mim_str(a, s->len);
    char *d = (char *)r->data;
    for (int64_t i = 0; i < s->len; i++) {
        if (upper && d[i] >= 'a' && d[i] <= 'z') d[i] = (char)(d[i] - 32);
        if (!upper && d[i] >= 'A' && d[i] <= 'Z') d[i] = (char)(d[i] + 32);
    }
    return r;
}

mim_val *mim_std_upper(mim_val *s) { return map_bytes(s, 1, "upper"); }
mim_val *mim_std_lower(mim_val *s) { return map_bytes(s, 0, "lower"); }

mim_val *mim_std_repeat(mim_val *s, mim_val *n) {
    const char *a = str_arg(s, "repeat");
    int64_t k = int_arg(n, "repeat");
    if (k < 0) mim_panic("repeat: the count cannot be negative");
    int64_t m = s->len;
    mim_val *r = alloc(MIM_CHAR, 1, m * k);
    char *d = (char *)r->data;
    /* one letter: a fill; more: the copies made so far copied again (a
     * copy a piece was a call per letter: `repeat("(", 4)`, runs of a
     * letter) */
    if (m == 1) memset(d, a[0], (size_t)k);
    else if (m > 0 && k > 0) {
        memcpy(d, a, (size_t)m);
        int64_t done = m, total = m * k;
        while (done < total) {
            int64_t n = done < total - done ? done : total - done;
            memcpy(d + done, d, (size_t)n);
            done += n;
        }
    }
    d[m * k] = 0;
    return r;
}

/* string(x): any value as text, the way print shows it */
mim_val *mim_std_string(mim_val *v) {
    if (is_str(v)) {
        mim_retain(v);
        return v;
    }
    /* a whole number: its digits straight into the text (no buffer of the
     * heap's grown and freed for each one) */
    if (v && v->rank == 0 && IS_INTDT(v->dtype) && v->dtype != MIM_U64) {
        char buf[24];
        return mim_str(buf, (int64_t)fmt_i64(buf, geti(v, 0)));
    }
    sbuf b = {0};
    fmt_val(&b, v, 0);
    mim_val *r = mim_str(b.p ? b.p : "", (int64_t)b.n);
    free(b.p);
    return r;
}

static int parse_i64(const mim_val *s, int64_t *out) {
    if (!is_str(s) || s->len == 0) return 0;
    char *end;
    errno = 0;
    long long x = strtoll((const char *)s->data, &end, 10);
    if (errno || end != (const char *)s->data + s->len) return 0;
    *out = x;
    return 1;
}

static int parse_f64(const mim_val *s, double *out) {
    if (!is_str(s) || s->len == 0) return 0;
    char *end;
    double x = strtod((const char *)s->data, &end);
    if (end != (const char *)s->data + s->len) return 0;
    *out = x;
    return 1;
}

mim_val *mim_std_is_int(mim_val *s) {
    int64_t x;
    return mim_bool(parse_i64(s, &x));
}

mim_val *mim_std_to_int(mim_val *s) {
    int64_t x;
    if (!parse_i64(s, &x)) mim_panic("to_int: not an integer");
    return mim_int(x);
}

/* is_int(s) / to_int(s) for compiled code, as numbers (no boxed answer).
 * A plain decimal of up to 18 digits, with a "-" or none, read here (what
 * strtoll gives for it); anything else (spaces, "+", longer) by
 * parse_i64, as before. 1: *out holds the number; 0: not an integer */
static int int_fast(const mim_val *s, int64_t *out) {
    if (is_str(s) && s->len > 0 && s->len <= 19) {
        const unsigned char *a = (const unsigned char *)s->data;
        int64_t n = s->len, i = a[0] == '-';
        if (n - i >= 1 && n - i <= 18) {
            int64_t x = 0;
            for (; i < n; i++) {
                unsigned d = (unsigned)a[i] - '0';
                if (d > 9) break;
                x = x * 10 + d;
            }
            if (i == n) {
                *out = a[0] == '-' ? -x : x;
                return 1;
            }
        }
    }
    return parse_i64(s, out);
}

int64_t mim_is_int_raw(mim_val *s) {
    int64_t x;
    return int_fast(s, &x);
}

/* all(sort(xs) == ⍳ n + c), xs a list of n integers: whether it holds
 * c … c + n - 1, each once, which is what its sorted copy equalling the
 * range means. One pass and a table of what was seen, no sort (a
 * sudoku's groups: nine numbers each). Lengths were checked before. */
int64_t mim_perm_range(mim_val *xs, int64_t n, int64_t c) {
    mim_val *v = xs;
    mim_val *conv = NULL;
    if (!xs || xs->dtype != MIM_I64 || xs->rank != 1) {
        conv = mim_vec_as(xs, MIM_I64);
        v = conv;
    }
    int64_t ok = 1;
    if (!v || v->dtype != MIM_I64 || v->len != n) {
        ok = 0;
    } else if (n <= 64) {
        /* n values, each inside, covering all n places: each once. No
         * branch per value (a sudoku group is nine) */
        const int64_t *d = (const int64_t *)v->data;
        uint64_t seen = 0, out = 0;
        for (int64_t i = 0; i < n; i++) {
            uint64_t k = (uint64_t)d[i] - (uint64_t)c;
            out |= k >= (uint64_t)n;
            seen |= (uint64_t)1 << (k & 63);
        }
        uint64_t all = n == 64 ? ~(uint64_t)0 : ((uint64_t)1 << n) - 1;
        ok = !out && seen == all;
    } else {
        const int64_t *d = (const int64_t *)v->data;
        unsigned char *seen = calloc((size_t)n, 1);
        if (!seen) mim_panic("out of memory");
        for (int64_t i = 0; i < n; i++) {
            uint64_t k = (uint64_t)d[i] - (uint64_t)c;
            if (k >= (uint64_t)n || seen[k]) {
                ok = 0;
                break;
            }
            seen[k] = 1;
        }
        free(seen);
    }
    if (conv) mim_release(conv);
    return ok;
}

int64_t mim_to_int_raw(mim_val *s) {
    int64_t x;
    if (!int_fast(s, &x)) mim_panic("to_int: not an integer");
    return x;
}

mim_val *mim_std_is_float(mim_val *s) {
    double x;
    return mim_bool(parse_f64(s, &x));
}

mim_val *mim_std_to_float(mim_val *s) {
    double x;
    if (!parse_f64(s, &x)) mim_panic("to_float: not a number");
    return mim_float(x);
}

/* ==== lists ================================================================ */

/* a list with x appended (a copy: values are immutable) */
/* ==== owned list updates (push, concat, put on a list held once) ==========
 * `{ s with out: push(s.out, x) }` on a record held once detaches the field
 * and hands the list over (codegen: the steal in `with`). With the only
 * reference, a list of plain elements grows or changes in place; growth past
 * its block moves it once to a malloc'd block with room to spare, then
 * realloc grows it (amortised O(1) per push, as a C vector). Anything else
 * takes the usual copying path; the result is the same either way. */
#if defined(MIM_VM)
static size_t block_usable(void *p) { return big_usable(p); }
#elif defined(__APPLE__)
#include <malloc/malloc.h>
static size_t block_usable(void *p) { return malloc_size(p); }
#else
#include <malloc.h>
static size_t block_usable(void *p) { return malloc_usable_size(p); }
#endif

mim_val *mim_std_push(mim_val *xs, mim_val *x);
mim_val *mim_std_put(mim_val *m, mim_val *k, mim_val *v);
mim_val *mim_std_put_own(mim_val *xs, mim_val *k, mim_val *v);

static int own_plain(const mim_val *xs) {
    if (!xs || xs->rank != 1 || IS_HANDLES(xs) || xs->dtype == MIM_MAP) return 0;
    int64_t rc = __atomic_load_n(&xs->rc, __ATOMIC_ACQUIRE);
    /* (held besides only by this thread's last conversions, mim_vec_as_memo:
     * let go, so the list still grows in place) */
    if (rc == 2 && conv_memo_drop(xs)) rc = __atomic_load_n(&xs->rc, __ATOMIC_ACQUIRE);
    return rc == 1;
}

/* xs (held once, plain elements) with room for n elements, len set to n;
 * may move */
/* A list grown here remembers its room (payload bytes) in `desc`, which a
 * plain list does not use otherwise (records, functions, maps and matrices
 * do); NULL: not known, ask the allocator. Copies of a list never copy its
 * header, so the number stays with its block. */
#define ROOM_OF(v) ((size_t)(uintptr_t)(v)->desc)
/* A list growing past the free lists inside a loop: a spare the loop let
 * go (the row the step before freed), when its room fits, instead of a new
 * block. A row built by `push` from one element (levenshtein's `cur`)
 * outgrew the pools at every row and took a fresh 4 KB block while the
 * last row's sat unused. (The spare's room: what growing it recorded in
 * desc, else what the allocator gave.) */
/* (always inlined into grow_owned, as it was before the runtime knew blocks
 * of their own on Linux and macOS: a call at each growth of a short list) */
static inline __attribute__((always_inline)) mim_val *spare_with_room(size_t need, size_t *room_out) {
    if (t_loop_depth <= 0) return NULL;
    for (int k = 0; k < SPARES; k++) {
        spare_t *s = &t_spare[k];
        if (!s->v) continue;
        size_t room = s->v->desc ? ROOM_OF(s->v) : block_usable(s->v) - sizeof(mim_val);
        if (room >= need && (room <= 8192 || room / 4 <= need)) {
            mim_val *v = s->v;
            s->v = NULL;
            *room_out = room;
            return v;
        }
    }
    return NULL;
}

/* A list grown in place stays in the pools up to this many bytes; past it
 * it takes a block of its own with room to spare (at least 4 KB), which a
 * loop's next row reuses (spares): a row grown by push to 45 numbers
 * (levenshtein) went through the 320 … 1024-byte classes at every row,
 * 31% more instructions. */
#define GROWN_POOLED 256

static mim_val *grow_owned(mim_val *xs, int64_t n) {
    int dt = xs->dtype;
    size_t es = elsize(dt);
    size_t old = payload_bytes(dt, xs->len), need = payload_bytes(dt, n);
    /* (a pooled block with its pool's room in desc: shrunk past the pool's
     * edge, mim_shrink_own; it stays a pooled block, of that pool) */
    int pooled = 1, c_old = class_of(dt, old);
    if (__builtin_expect(xs->desc != NULL, 0)) {
        pooled = ROOM_OF(xs) <= class_bytes[SIZE_CLASSES - 1];
        if (pooled) c_old = class_of(dt, ROOM_OF(xs));
    }
    if (c_old < SIZE_CLASSES && class_of(dt, need) <= c_old && pooled) {
        /* the same pooled block has room */
    } else if ((c_old >= SIZE_CLASSES || xs->desc) && (xs->desc ? ROOM_OF(xs) : block_usable(xs) - sizeof(mim_val)) >= need) {
        /* the malloc'd block has room (a short list grown here earlier has
         * one too: its room is in desc, though its length is a pool size) */
    } else if (c_old < SIZE_CLASSES && pooled && need <= GROWN_POOLED) {
        /* a pooled list growing into the next pool: a block of that pool.
         * (Given a 4 KB block of its own instead, a list of a few elements
         * kept a pool length, and went back to a pool's free list when
         * released: a word built letter by letter in a recursion left 4 KB
         * behind each time, 1 GB for 180,000 words. A block of its own is
         * now only for a list past the pools, and nothing shrinks a list in
         * place, so free_block, which picks by length, always frees it.) */
        size_t room = 0;
        mim_val *r = spare_with_room(need, &room);
        if (r) {
            /* (in a loop with a spare: straight into it, not through each
             * pool on the way, as a row grown by push from one element) */
            memcpy(r, xs, sizeof(mim_val) + old);
            heap_state *h = &t_heap;
            padded_count *lc = live_of(h);
            __atomic_store_n(&lc->n, lc->n + 1, __ATOMIC_RELAXED);
            free_block(h, xs);
            xs = r;
            xs->desc = (const mim_desc *)(uintptr_t)room;
        } else {
            /* four times the bytes it had, when more than it needs (16, 64,
             * 256): a list grown an element at a time crosses a class every
             * 16 bytes, and was copied at each (its room recorded, so it is
             * freed to that class and grown in place up to it) */
            size_t want = 4 * old > need ? 4 * old : need;
            if (want > GROWN_POOLED) want = GROWN_POOLED;
            int c_want = class_of(dt, want) < SIZE_CLASSES ? class_of(dt, want) : SIZE_CLASSES - 1;
            size_t grown = class_bytes[c_want];
            if (c_want > class_of(dt, need)) {
                r = alloc(dt, xs->rank, (int64_t)((grown - (es == 1)) / es));
                r->desc = (const mim_desc *)(uintptr_t)grown;
            } else {
                r = alloc(dt, xs->rank, n);
            }
            memcpy(r->data, xs->data, old);
            r->rc = xs->rc;
            free_block(&t_heap, xs);
            xs = r;
        }
    } else {
        /* twice what is needed, for the appends to come; one append far
         * past the list (`concat(header, body)`, a body of megabytes) is
         * given what it needs and an eighth more, for a trailer */
        size_t cap = need > 2 * old + 4096 ? need + need / 8 : need * 2;
        if (cap < 4096) cap = 4096;
        if (c_old >= SIZE_CLASSES || !pooled) {
            mim_val *r = (mim_val *)big_realloc(xs, sizeof(mim_val) + cap);
            if (!r) mim_panic("out of memory");
            mim_big_pages(r, sizeof(mim_val) + cap);
            xs = r;
        } else {
            size_t room = 0;
            mim_val *r = spare_with_room(need, &room);
            if (r) {
                cap = room;
            } else {
                r = (mim_val *)big_malloc(sizeof(mim_val) + cap);
                if (!r) mim_panic("out of memory");
                /* (a short list grown into megabytes: backed by 2 MB pages
                 * as any block that size, not faulted in 4 KB at a time) */
                mim_big_pages(r, sizeof(mim_val) + cap);
            }
            memcpy(r, xs, sizeof(mim_val) + old);
            heap_state *h = &t_heap;
            padded_count *lc = live_of(h);
            __atomic_store_n(&lc->n, lc->n + 1, __ATOMIC_RELAXED);
            free_block(h, xs);
            xs = r;
        }
        xs->desc = (const mim_desc *)(uintptr_t)cap;
    }
    xs->len = n;
    if (es == 1) ((char *)xs->data)[n] = 0;
    return xs;
}

/* push(xs, x), xs owned */
mim_val *mim_std_push_own(mim_val *xs, mim_val *x) {
    if (own_plain(xs) && x != xs && x && x->rank == 0 && x->dtype == xs->dtype) {
        int64_t n = xs->len;
        xs = grow_owned(xs, n + 1);
        memcpy((char *)xs->data + (size_t)n * elsize(xs->dtype), x->data, elsize(xs->dtype));
        return xs;
    }
    /* an integer that is a byte onto bytes: stays bytes, in place */
    if (own_plain(xs) && xs->dtype == MIM_U8 && x && x->rank == 0 && IS_INTDT(x->dtype) && geti(x, 0) >= 0 && geti(x, 0) <= 255) {
        int64_t n = xs->len, b = geti(x, 0);
        xs = grow_owned(xs, n + 1);
        ((uint8_t *)xs->data)[n] = (uint8_t)b;
        return xs;
    }
    mim_val *r = mim_std_push(xs, x);
    mim_release(xs);
    return r;
}

/* xs (owned) with room for `extra` more elements, its length unchanged: a
 * function counting down to 0 that pushes one element at each step
 * (`generate(n - 1, y, push(acc, …))`) reserves its whole result once, not
 * doubling its way up (movingavg's 10,000,000 floats: 128 MB of copies and
 * the pages behind them). Anything but a plain list held once: as it is. */
mim_val *mim_reserve_own(mim_val *xs, int64_t extra) {
    if (extra <= 0 || !own_plain(xs)) return xs;
    int64_t n = xs->len;
    size_t need = payload_bytes(xs->dtype, n + extra);
    /* (within the pools: as it is; a pooled block is freed by its length,
     * so room reserved there would be lost) */
    if (need <= GROWN_POOLED) return xs;
    if (xs->desc && ROOM_OF(xs) >= need) return xs;
    xs = grow_owned(xs, n + extra);
    xs->len = n;
    if (elsize(xs->dtype) == 1) ((char *)xs->data)[n] = 0;
    return xs;
}

/* concat(xs, ys), xs owned */
/* every number of a list of i64 a byte (0 … 255): their bits or'd */
static int i64s_bytes(const mim_val *v) {
    const int64_t *x = (const int64_t *)v->data;
    uint64_t all = 0;
    for (int64_t k = 0; k < v->len; k++) all |= (uint64_t)x[k];
    return all <= 255;
}

/* concat of a list of bytes and a list of i64, either first: bytes when
 * every number of the other is a byte (as `push` of a byte onto bytes stays
 * bytes; the compiler, where it proved them bytes, typed it so), else a list
 * of i64. One copy, no boxed numbers between. */
static mim_val *concat_u8_i64(const mim_val *xs, const mim_val *ys) {
    /* (bytes first, as `push` onto bytes; i64s first stay i64s, as before) */
    int dt = xs->dtype == MIM_U8 && i64s_bytes(ys) ? MIM_U8 : MIM_I64;
    mim_val *r = alloc(dt, 1, xs->len + ys->len);
    const mim_val *parts[2] = {xs, ys};
    int64_t at = 0;
    for (int s = 0; s < 2; s++) {
        const mim_val *v = parts[s];
        if (v->dtype == dt) memcpy((char *)r->data + (size_t)at * elsize(dt), v->data, (size_t)v->len * elsize(dt));
        else if (dt == MIM_U8)
            for (int64_t k = 0; k < v->len; k++) ((uint8_t *)r->data)[at + k] = (uint8_t)((const int64_t *)v->data)[k];
        else
            for (int64_t k = 0; k < v->len; k++) ((int64_t *)r->data)[at + k] = ((const uint8_t *)v->data)[k];
        at += v->len;
    }
    return r;
}

static int u8_i64_pair(const mim_val *xs, const mim_val *ys) {
    return xs && ys && xs->rank == 1 && ys->rank == 1 && ((xs->dtype == MIM_U8 && ys->dtype == MIM_I64) || (xs->dtype == MIM_I64 && ys->dtype == MIM_U8));
}

mim_val *mim_std_concat_own(mim_val *xs, mim_val *ys) {
    /* numbers that are bytes onto bytes held once: in place, narrowed */
    if (own_plain(xs) && xs->dtype == MIM_U8 && ys && ys != xs && ys->rank == 1 && ys->dtype == MIM_I64 && i64s_bytes(ys)) {
        int64_t n = xs->len, m = ys->len;
        xs = grow_owned(xs, n + m);
        for (int64_t k = 0; k < m; k++) ((uint8_t *)xs->data)[n + k] = (uint8_t)((const int64_t *)ys->data)[k];
        return xs;
    }
    if (own_plain(xs) && ys != xs && ys && ys->rank == 1 && ys->dtype == xs->dtype && xs->dtype != MIM_CHAR) {
        int64_t n = xs->len, m = ys->len;
        size_t es = elsize(xs->dtype);
        xs = grow_owned(xs, n + m);
        memcpy((char *)xs->data + (size_t)n * es, ys->data, (size_t)m * es);
        return xs;
    }
    mim_val *r = mim_std_concat(xs, ys);
    mim_release(xs);
    return r;
}

/* concat(xs, ys), ys a temporary handed over (released here): xs put in
 * front of ys in place when ys is held once, of plain elements, and xs no
 * longer than it (moving ys's elements up costs no more than copying them).
 * `concat([first], rest)` over a computed list of millions copied them all
 * into a third list, three lists alive at once. */
mim_val *mim_std_concat_onto(mim_val *xs, mim_val *ys) {
    if (own_plain(ys) && xs && xs != ys && xs->rank == 1 && xs->dtype == ys->dtype && ys->dtype != MIM_CHAR && xs->len <= ys->len) {
        int64_t n = xs->len, m = ys->len;
        size_t es = elsize(ys->dtype);
        ys = grow_owned(ys, n + m);
        memmove((char *)ys->data + (size_t)n * es, ys->data, (size_t)m * es);
        memcpy(ys->data, xs->data, (size_t)n * es);
        return ys;
    }
    mim_val *r = mim_std_concat(xs, ys);
    mim_release(ys);
    return r;
}

/* a + b on texts, a owned: b appended to a in place when nothing else holds
 * a (room for the appends to come kept, as push keeps it), else a new text
 * and a released. `acc + part` handed down a recursion copied acc at every
 * step, time growing with the square of the text's length. (Both text: the
 * compiler checked their types) */
mim_val *mim_text_add_own(mim_val *a, mim_val *b) {
    if (own_plain(a) && a->dtype == MIM_CHAR && b && b != a && b->dtype == MIM_CHAR && b->rank == 1)
        return mim_text_join_add(a, b, b, 1);
    mim_val *r = mim_std_concat(a, b);
    mim_release(a);
    return r;
}

/* acc + char_of(c), acc owned: the character's UTF-8 bytes appended in
 * place, no one-character text made and let go for each (`random_word`'s
 * letters). A code that is not a character stops as char_of does. */
mim_val *mim_char_of_i64(int64_t c);
mim_val *mim_text_add_char_own(mim_val *a, int64_t c) {
    if (c >= 0 && c < 0x80 && own_plain(a) && a->dtype == MIM_CHAR) {
        int64_t n = a->len;
        if (payload_bytes(MIM_CHAR, n + 1) <= text_room(a)) {
            a->data[n] = (char)c;
            a->len = n + 1;
            a->data[n + 1] = 0;
            return a;
        }
    }
    /* the first letter onto the empty text (a shared literal): the text of
     * that letter, made at once */
    if (c >= 0 && c < 0x80 && a && a->dtype == MIM_CHAR && a->rank == 1 && a->len == 0) {
        char one = (char)c;
        mim_val *r = mim_str(&one, 1);
        mim_release(a);
        return r;
    }
    mim_val *b = mim_char_of_i64(c);
    mim_val *r = mim_text_add_own(a, b);
    mim_release(b);
    return r;
}

/* The same for a list of i64 with raw numbers (compiled code: no boxing).
 * Anything else (not held once, not i64, out of range) takes the usual path. */
mim_val *mim_push_i64_own(mim_val *xs, int64_t v) {
    if (own_plain(xs) && xs->dtype == MIM_I64) {
        int64_t n = xs->len;
        xs = grow_owned(xs, n + 1);
        ((int64_t *)xs->data)[n] = v;
        return xs;
    }
    mim_val *x = mim_int(v);
    mim_val *r = mim_std_push_own(xs, x);
    mim_release(x);
    return r;
}

/* The same for a list of f64 and a raw float: `push(acc, y / 64)` handed
 * down a recursion boxed each number, pushed the box's value and freed it */
mim_val *mim_push_f64_own(mim_val *xs, double v) {
    if (own_plain(xs) && xs->dtype == MIM_F64) {
        int64_t n = xs->len;
        xs = grow_owned(xs, n + 1);
        ((double *)xs->data)[n] = v;
        return xs;
    }
    mim_val *x = mim_float(v);
    mim_val *r = mim_std_push_own(xs, x);
    mim_release(x);
    return r;
}

/* xs (owned) as a list of i64 held once, of one dimension: as it is when
 * it already is, else a copy (released): what a loop keeping the list's
 * length in registers starts from (codegen's ir_loop) */
/* n i64s copied by a loop the compiler vectorises, not a call of the C
 * library's memcpy (on Windows the DLL's, slower for this than SSE loads
 * and stores: coins copies its 24 MB list per coin) */
__attribute__((no_builtin("memcpy"))) static void copy_i64(int64_t *restrict d, const int64_t *restrict s, int64_t n) {
    for (int64_t k = 0; k < n; k++) d[k] = s[k];
}

mim_val *mim_own_i64(mim_val *xs) {
    if (own_plain(xs) && xs->dtype == MIM_I64) return xs;
    int64_t n = xs ? xs->len : 0;
    mim_val *r = mim_alloc_vec(MIM_I64, n);
    if (n > 0 && xs->dtype == MIM_I64) copy_i64((int64_t *)r->data, (const int64_t *)xs->data, n); /* (held elsewhere: one copy) */
    else
        for (int64_t k = 0; k < n; k++) ((int64_t *)r->data)[k] = geti(xs, k);
    mim_release(xs);
    return r;
}

/* A list of bytes held once by the caller (a loop keeping a record's field
 * of bytes in registers): xs itself when it is one, else a copy (a list of
 * other numbers converted, one that is not a byte stopping the program). */
mim_val *mim_own_u8(mim_val *xs) {
    if (own_plain(xs) && xs->dtype == MIM_U8) return xs;
    mim_val *r = xs ? mim_vec_as(xs, MIM_U8) : mim_alloc_vec(MIM_U8, 0);
    if (r == xs) {
        /* (shared: a copy of its own) */
        mim_val *c = mim_alloc_vec(MIM_U8, xs->len);
        memcpy(c->data, xs->data, (size_t)xs->len);
        mim_release(r);
        r = c;
    }
    mim_release(xs);
    return r;
}

static void not_a_byte(int64_t v) {
    char buf[128];
    snprintf(buf, sizeof buf, "%lld is not a byte (0 … 255), in a list of bytes", (long long)v);
    mim_panic(buf);
}

/* concat(xs, ys) onto a list of bytes the compiler keeps bytes (a loop's
 * field of bytes): ys of bytes or of numbers each a byte (else the program
 * stops), xs grown in place when held once. Always a list of bytes. */
mim_val *mim_concat_bytes_own(mim_val *xs, mim_val *ys) {
    if (ys && ys->rank == 1 && ys->dtype != MIM_U8)
        for (int64_t k = 0; k < ys->len; k++) {
            int64_t v = geti(ys, k);
            if (v < 0 || v > 255) not_a_byte(v);
        }
    mim_val *b = ys && ys->dtype != MIM_U8 ? mim_vec_as(ys, MIM_U8) : (mim_retain(ys), ys);
    mim_val *r = mim_std_concat_own(mim_own_u8(xs), b);
    mim_release(b);
    return r;
}

/* concat(xs, x ⥊ [n]) onto a list of bytes the compiler keeps bytes */
mim_val *mim_fill_u8_own(mim_val *xs, int64_t v, int64_t n) {
    if (n < 0) mim_panic("⥊ (reshape): negative dimension");
    if (v < 0 || v > 255) not_a_byte(v);
    xs = mim_own_u8(xs);
    int64_t k = xs->len;
    xs = grow_owned(xs, k + n);
    memset((uint8_t *)xs->data + k, (int)v, (size_t)n);
    return xs;
}

/* push(xs, v) on a list of bytes held once, with a raw number: no boxing;
 * anything else (shared, not a byte) goes the general way */
mim_val *mim_push_u8_own(mim_val *xs, int64_t v) {
    if (own_plain(xs) && xs->dtype == MIM_U8 && v >= 0 && v <= 255) {
        int64_t n = xs->len;
        xs = grow_owned(xs, n + 1);
        ((uint8_t *)xs->data)[n] = (uint8_t)v;
        return xs;
    }
    mim_val *x = mim_int(v);
    mim_val *r = mim_std_push_own(xs, x);
    mim_release(x);
    return r;
}

/* concat(xs, the m numbers at ys) where the compiler typed the result a
 * list of bytes, every number proven one (a short list kept in registers
 * appended to a record's field of bytes): in place when xs is bytes held
 * once; a number that is not a byte stops the program */
mim_val *mim_concat_u8_i64s_own(mim_val *xs, const int64_t *ys, int64_t m) {
    for (int64_t k = 0; k < m; k++)
        if (ys[k] < 0 || ys[k] > 255) not_a_byte(ys[k]);
    if (own_plain(xs) && xs->dtype == MIM_U8) {
        int64_t n = xs->len;
        xs = grow_owned(xs, n + m);
        for (int64_t k = 0; k < m; k++) ((uint8_t *)xs->data)[n + k] = (uint8_t)ys[k];
        return xs;
    }
    mim_val *y = alloc(MIM_U8, 1, m);
    for (int64_t k = 0; k < m; k++) ((uint8_t *)y->data)[k] = (uint8_t)ys[k];
    mim_val *r = mim_std_concat_own(xs, y);
    mim_release(y);
    return r;
}

/* push or concat of the m numbers at ys onto a record's field declared or
 * kept a list of bytes (outside a loop keeping it in registers): bytes when
 * every number is one; else the list becomes one of i64, as `push` of a
 * number that is not a byte onto bytes does everywhere */
mim_val *mim_concat_i64_own(mim_val *xs, const int64_t *ys, int64_t m);
mim_val *mim_append_u8_i64s_own(mim_val *xs, const int64_t *ys, int64_t m) {
    uint64_t all = 0;
    for (int64_t k = 0; k < m; k++) all |= (uint64_t)ys[k];
    if (all <= 255 || !xs || xs->rank != 1 || (xs->dtype != MIM_U8 && xs->dtype != MIM_I64)) return mim_concat_u8_i64s_own(xs, ys, m);
    mim_val *w = mim_vec_as(xs, MIM_I64);
    mim_release(xs);
    return mim_concat_i64_own(w, ys, m);
}

mim_val *mim_concat_i64_own(mim_val *xs, const int64_t *ys, int64_t m) {
    if (own_plain(xs) && xs->dtype == MIM_I64) {
        int64_t n = xs->len;
        xs = grow_owned(xs, n + m);
        memcpy((int64_t *)xs->data + n, ys, sizeof(int64_t) * (size_t)m);
        return xs;
    }
    mim_val *y = alloc(MIM_I64, 1, m);
    memcpy(y->data, ys, sizeof(int64_t) * (size_t)m);
    mim_val *r = mim_std_concat_own(xs, y);
    mim_release(y);
    return r;
}

/* concat(xs, v ⥊ [n]) on a list of i64 held once, with raw numbers: the
 * copies written straight into the list, no list of them made first */
mim_val *mim_fill_i64_own(mim_val *xs, int64_t v, int64_t n) {
    if (n < 0) mim_panic("⥊ (reshape): negative dimension");
    if (own_plain(xs) && xs->dtype == MIM_I64) {
        int64_t k = xs->len;
        xs = grow_owned(xs, k + n);
        int64_t *d = (int64_t *)xs->data + k;
        for (int64_t j = 0; j < n; j++) d[j] = v;
        return xs;
    }
    mim_val *y = alloc(MIM_I64, 1, n);
    for (int64_t j = 0; j < n; j++) ((int64_t *)y->data)[j] = v;
    mim_val *r = mim_std_concat_own(xs, y);
    mim_release(y);
    return r;
}

/* xs (owned) as a list of i64 held once, grown by m elements not written
 * yet (its room reserved once): what a loop keeping its running values,
 * run over the cores, writes into, each chunk its own (codegen's assoc.rs) */
mim_val *mim_grow_i64_own(mim_val *xs, int64_t m) {
    xs = mim_own_i64(xs);
    if (m <= 0) return xs;
    xs = mim_reserve_own(xs, m);
    return grow_owned(xs, xs->len + m);
}

mim_val *mim_put_i64_own(mim_val *xs, int64_t i, int64_t v) {
    if (own_plain(xs) && xs->dtype == MIM_I64 && i >= 0 && i < xs->len) {
        ((int64_t *)xs->data)[i] = v;
        return xs;
    }
    mim_val *k = mim_int(i), *x = mim_int(v);
    mim_val *r = mim_std_put_own(xs, k, x);
    mim_release(k);
    mim_release(x);
    return r;
}

/* put and push on a list of i64 the caller only borrows (compiled code
 * that does not own it): a copy with the change, without boxing the numbers
 * or touching the list's count. Anything else takes the general path. */
mim_val *mim_put_i64(mim_val *xs, int64_t i, int64_t v) {
    if (xs && xs->rank == 1 && xs->dtype == MIM_I64 && i >= 0 && i < xs->len) {
        mim_val *r = alloc(MIM_I64, 1, xs->len);
        memcpy(r->data, xs->data, sizeof(int64_t) * (size_t)xs->len);
        ((int64_t *)r->data)[i] = v;
        return r;
    }
    mim_val *k = mim_int(i), *x = mim_int(v);
    mim_val *r = mim_std_put(xs, k, x);
    mim_release(k);
    mim_release(x);
    return r;
}

mim_val *mim_push_i64(mim_val *xs, int64_t v) {
    if (xs && xs->rank == 1 && xs->dtype == MIM_I64) {
        int64_t n = xs->len;
        mim_val *r = alloc(MIM_I64, 1, n + 1);
        memcpy(r->data, xs->data, sizeof(int64_t) * (size_t)n);
        ((int64_t *)r->data)[n] = v;
        return r;
    }
    mim_val *x = mim_int(v);
    mim_val *r = mim_std_push(xs, x);
    mim_release(x);
    return r;
}

/* The same three for a list of f64 and a raw float (the Mimic IR's puts
 * and pushes on `[f64]`): in place when held once, of f64 and in range;
 * anything else the general way (a copy, a conversion, or the message) */
mim_val *mim_own_f64(mim_val *xs) {
    if (own_plain(xs) && xs->dtype == MIM_F64) return xs;
    int64_t n = xs ? xs->len : 0;
    mim_val *r = mim_alloc_vec(MIM_F64, n);
    for (int64_t k = 0; k < n; k++) ((double *)r->data)[k] = getf(xs, k);
    mim_release(xs);
    return r;
}

mim_val *mim_put_f64_own(mim_val *xs, int64_t i, double v) {
    if (own_plain(xs) && xs->dtype == MIM_F64 && i >= 0 && i < xs->len) {
        ((double *)xs->data)[i] = v;
        return xs;
    }
    mim_val *k = mim_int(i), *x = mim_float(v);
    mim_val *r = mim_std_put_own(xs, k, x);
    mim_release(k);
    mim_release(x);
    return r;
}

mim_val *mim_put_f64(mim_val *xs, int64_t i, double v) {
    if (xs && xs->rank == 1 && xs->dtype == MIM_F64 && i >= 0 && i < xs->len) {
        mim_val *r = alloc(MIM_F64, 1, xs->len);
        memcpy(r->data, xs->data, sizeof(double) * (size_t)xs->len);
        ((double *)r->data)[i] = v;
        return r;
    }
    mim_val *k = mim_int(i), *x = mim_float(v);
    mim_val *r = mim_std_put(xs, k, x);
    mim_release(k);
    mim_release(x);
    return r;
}

mim_val *mim_push_f64(mim_val *xs, double v) {
    if (xs && xs->rank == 1 && xs->dtype == MIM_F64) {
        int64_t n = xs->len;
        mim_val *r = alloc(MIM_F64, 1, n + 1);
        memcpy(r->data, xs->data, sizeof(double) * (size_t)n);
        ((double *)r->data)[n] = v;
        return r;
    }
    mim_val *x = mim_float(v);
    mim_val *r = mim_std_push(xs, x);
    mim_release(x);
    return r;
}

/* put(xs, i, v) on a list of bytes held once, with raw numbers: no boxing;
 * anything else (shared, out of range, not a byte) goes the general way,
 * which copies, converts or stops with the same message */
mim_val *mim_put_u8_own(mim_val *xs, int64_t i, int64_t v) {
    if (own_plain(xs) && xs->dtype == MIM_U8 && i >= 0 && i < xs->len && v >= 0 && v <= 255) {
        ((uint8_t *)xs->data)[i] = (uint8_t)v;
        return xs;
    }
    mim_val *k = mim_int(i), *x = mim_int(v);
    mim_val *r = mim_std_put_own(xs, k, x);
    mim_release(k);
    mim_release(x);
    return r;
}

/* put(xs, i, v) on a list of bytes kept in registers where the compiled
 * code's check failed: the index out of range or the number not a byte,
 * either of which stops the program here */
mim_val *mim_put_u8_fail(mim_val *xs, int64_t i, int64_t v) {
    if (i >= 0 && i < xs->len && (v < 0 || v > 255)) not_a_byte(v);
    return mim_put_u8_own(xs, i, v);
}

/* put(xs, i, v) off the fast path, xs owned. Held once but the value's
 * type differs (an integer into bytes, a float into integers): the indexed
 * store converts it exactly as the copying path does, in place when it can.
 * (Out of line, so the fast path stays small enough to inline.) */
static __attribute__((noinline, cold)) mim_val *put_own_slow(mim_val *xs, mim_val *k, mim_val *v) {
    if (own_plain(xs) && v != xs) {
        mim_val *slot = xs;
        mim_set_index(&slot, k, v);
        return slot;
    }
    mim_val *r = mim_std_put(xs, k, v);
    mim_release(xs);
    return r;
}

/* put(xs, i, v) on a list, xs owned */
/* A `let mut` list a loop only reads and writes element by element, made
 * held once before the loop (a copy when it is shared, as its first write
 * would have made one): the list, and in *len its length when it is then a
 * plain one-dimensional list of dtype dt (the loop's element writes need
 * no check of its count or kind; they keep its length), else -1. */
mim_val *mim_loop_list(mim_val *xs, int32_t dt, int64_t *len) {
    *len = -1;
    if (!xs || xs->rank != 1 || xs->dtype != dt || IS_HANDLES(xs)) return xs;
    if (__atomic_load_n(&xs->rc, __ATOMIC_ACQUIRE) != 1) {
        mim_val *c = alloc(dt, 1, xs->len);
        memcpy(c->data, xs->data, payload_bytes(dt, xs->len));
        mim_release(xs);
        xs = c;
    }
    *len = xs->len;
    return xs;
}

mim_val *mim_std_put_own(mim_val *xs, mim_val *k, mim_val *v) {
    if (own_plain(xs) && v != xs && k && k->rank == 0 && IS_INTDT(k->dtype) && v && v->rank == 0 && v->dtype == xs->dtype) {
        int64_t i = geti(k, 0);
        if (i >= 0 && i < xs->len) {
            memcpy((char *)xs->data + (size_t)i * elsize(xs->dtype), v->data, elsize(xs->dtype));
            return xs;
        }
    }
    return put_own_slow(xs, k, v);
}

mim_val *mim_std_push(mim_val *xs, mim_val *x) {
    need(xs, "push");
    if (xs->rank == 0) mim_panic("push: expected a list or array");
    if (xs->rank >= 2) mim_panic("push: expected a list, found a matrix (reshape it with ⥊ first)");
    if (xs->dtype == MIM_U8 && x && x->rank == 0 && x->dtype != MIM_F64 && geti(x, 0) >= 0 && geti(x, 0) <= 255) {
        mim_val *r = alloc(MIM_U8, 1, xs->len + 1); /* a byte onto bytes stays bytes */
        memcpy(r->data, xs->data, (size_t)xs->len);
        ((uint8_t *)r->data)[xs->len] = (uint8_t)geti(x, 0);
        return r;
    }
    int64_t n = xs->len;
    /* a plain list and a value of its kind: one copy of the elements (the
     * general way below boxes every element, then unboxes them again) */
    if (x && x != xs && x->rank == 0 && x->dtype == xs->dtype && !IS_HANDLES(xs) && xs->dtype != MIM_CHAR) {
        size_t es = elsize(xs->dtype);
        mim_val *r = alloc(xs->dtype, 1, n + 1);
        memcpy(r->data, xs->data, (size_t)n * es);
        memcpy((char *)r->data + (size_t)n * es, x->data, es);
        return r;
    }
    /* a value held by reference (a text, a list, a record) onto an empty
     * list or a list of such values: the list of them, made directly, as
     * list_take would (a stack of brackets starting from `[]` in every
     * call took a malloc and a free for the list of one) */
    if (x && x != xs && (x->rank != 0 || IS_HANDLES(x)) && (n == 0 || (xs->dtype == MIM_BOXED && xs->rank == 1))) {
        mim_val *r = alloc(MIM_BOXED, 1, n + 1);
        mim_val **d = (mim_val **)r->data, **s = n > 0 ? (mim_val **)xs->data : NULL;
        for (int64_t i = 0; i < n; i++) {
            mim_retain(s[i]);
            d[i] = s[i];
        }
        mim_retain(x);
        d[n] = x;
        return r;
    }
    mim_val **tmp = (mim_val **)malloc(sizeof(mim_val *) * (size_t)(n + 1));
    for (int64_t i = 0; i < n; i++) tmp[i] = scalar_at(xs, i);
    mim_retain(x);
    tmp[n] = x;
    mim_val *r = list_take(n + 1, tmp);
    free(tmp);
    return r;
}

/* flatten's fast way: a list of lists that all hold one plain element type
 * (numbers, bytes, booleans), or all hold values by reference (texts,
 * records, lists: the references copied, each counted once more), with
 * empty lists of any type among them. By reference only when the first
 * element is a reference, so the result is the list the general way makes
 * (which gives a list of numbers when every element is a number). The
 * element type, or -1: the general way. */
static int flat_kind(mim_val *xss) {
    if (!xss || xss->rank != 1 || xss->dtype != MIM_BOXED || xss->len == 0) return -1;
    mim_val **xs = (mim_val **)xss->data;
    int64_t first = 0;
    while (first < xss->len && xs[first]->rank == 1 && xs[first]->len == 0) first++;
    if (first == xss->len) first = 0; /* all empty: the first one's type */
    mim_val *f = xs[first];
    int dt = f->dtype;
    if (f->rank != 1 || dt == MIM_CHAR || (IS_HANDLES(f) && dt != MIM_BOXED)) return -1;
    if (dt == MIM_BOXED && f->len > 0) {
        mim_val *e = ((mim_val **)f->data)[0];
        if (!e || (e->rank == 0 && !IS_HANDLES(e))) return -1;
    }
    for (int64_t i = 0; i < xss->len; i++)
        if (xs[i]->rank != 1 || (xs[i]->dtype != dt && xs[i]->len != 0)) return -1;
    return dt;
}

mim_val *mim_std_flat_plain(mim_val *xss) { return mim_bool(flat_kind(xss) >= 0); }

/* the lists flat_plain accepted, joined: one allocation, one copy each */
mim_val *mim_std_concat_plain(mim_val *xss) {
    mim_val **xs = (mim_val **)xss->data;
    int dt = flat_kind(xss);
    size_t es = elsize(dt);
    int64_t n = 0;
    for (int64_t i = 0; i < xss->len; i++) n += xs[i]->len;
    mim_val *r = alloc(dt, 1, n);
    char *at = (char *)r->data;
    for (int64_t i = 0; i < xss->len; i++) {
        if (xs[i]->len == 0) continue;
        memcpy(at, xs[i]->data, (size_t)xs[i]->len * es);
        if (dt == MIM_BOXED)
            for (int64_t j = 0; j < xs[i]->len; j++) mim_retain(((mim_val **)at)[j]);
        at += (size_t)xs[i]->len * es;
    }
    return r;
}

/* concat of lists of i64, of their takes and drops and of numbers, made
 * as one list at its whole length, each piece copied in (the IR's
 * Op::Join): `concat([x], concat(t ↑ r, t ↓ (r + 1)))` makes one list where
 * it made four. A piece: a list whole (kind 0), its take (1) or drop (2) of
 * `n` as `↑`/`↓` count it, the number `n` (3), a place for `n` elements
 * left for a map the caller writes there (4: the place's address written
 * back into `xs`; the map's elements go straight into the list), or a list
 * whole handed over (5: the join made in its block where it can be, see
 * join_own; else read as a whole list and released after). */
typedef struct {
    mim_val *xs;
    int64_t n;
    int64_t kind;
} mim_piece;

static int64_t join_len(const mim_piece *ps, int64_t np) {
    int64_t total = 0;
    for (int64_t p = 0; p < np; p++) {
        if (ps[p].kind == 3) {
            total++;
            continue;
        }
        if (ps[p].kind == 4) {
            total += ps[p].n;
            continue;
        }
        mim_val *xs = ps[p].xs;
        if (!xs || xs->rank == 0) mim_panic(ps[p].kind ? "take/drop expects a vector on the left" : "concat expects lists");
        int64_t len = dim_of(xs, 0), n = ps[p].n, k = count_size(n);
        if (k > len) k = len;
        total += ps[p].kind == 0 ? len : ps[p].kind == 1 ? k : len - k;
    }
    return total;
}

static void join_fill(mim_piece *ps, int64_t np, mim_val *r) {
    int64_t *out = (int64_t *)r->data, at = 0;
    for (int64_t p = 0; p < np; p++) {
        if (ps[p].kind == 3) {
            out[at++] = ps[p].n;
            continue;
        }
        if (ps[p].kind == 4) {
            ps[p].xs = (mim_val *)(void *)(out + at);
            at += ps[p].n;
            continue;
        }
        mim_val *xs = ps[p].xs;
        int64_t len = dim_of(xs, 0), n = ps[p].n, k = count_size(n), lo = 0, m = len;
        if (k > len) k = len;
        if (ps[p].kind == 1) {
            lo = n >= 0 ? 0 : len - k;
            m = k;
        } else if (ps[p].kind == 2) {
            lo = n >= 0 ? k : 0;
            m = len - k;
        }
        if (xs->rank == 1 && xs->dtype == MIM_I64) memcpy(out + at, (int64_t *)xs->data + lo, (size_t)m * sizeof(int64_t));
        else
            for (int64_t j = 0; j < m; j++) out[at + j] = geti(xs, lo + j);
        at += m;
    }
}

void mim_byte_fail(int64_t v, int64_t i, const char *at) __attribute__((noreturn));

/* The lists handed over to a join (kind 5) released, piece `keep` (the one
 * the join was made in) excepted. */
static void join_release(mim_piece *ps, int64_t np, int64_t keep) {
    for (int64_t p = 0; p < np; p++)
        if (ps[p].kind == 5 && p != keep) mim_release(ps[p].xs);
}

/* A join made in the block of a list handed over to it (kind 5), of the
 * join's kind (MIM_I64 or MIM_U8), held once and the longest such, when
 * its block has room for the whole join: its elements moved up to where
 * they go and the other pieces written around them, no second block made.
 * A header put in front of megabytes built in a loop (`concat(header,
 * out)`) made a new block of that size and filled it: fresh memory, given
 * and zeroed by the system again at each call. NULL when no piece can be
 * (nothing released then). */
static mim_val *join_own(mim_piece *ps, int64_t np, int dt) {
    int64_t best = -1;
    for (int64_t p = 0; p < np; p++) {
        mim_val *xs = ps[p].xs;
        if (ps[p].kind != 5 || !own_plain(xs) || xs->dtype != dt || xs->rank != 1) continue;
        if (best < 0 || xs->len > ps[best].xs->len) best = p;
    }
    if (best < 0) return NULL;
    mim_val *xs = ps[best].xs;
    /* (no other piece reads it: it is held once, but a piece may lend it) */
    for (int64_t p = 0; p < np; p++)
        if (p != best && ps[p].kind != 3 && ps[p].kind != 4 && ps[p].xs == xs) return NULL;
    int64_t total = join_len(ps, np), len = xs->len, before = join_len(ps, best);
    size_t es = elsize(dt);
    /* (room where it is: a block of its own past the pools, or grown
     * there with its room recorded; a pooled list would move) */
    size_t room = xs->desc ? ROOM_OF(xs) : class_of(dt, payload_bytes(dt, len)) >= SIZE_CLASSES ? block_usable(xs) - sizeof(mim_val) : 0;
    if (room < payload_bytes(dt, total)) return NULL;
#if defined(MIM_VM) && defined(_WIN32)
    /* (a block kept from a bigger list, which cannot be split: the join is
     * made apart, so the block goes back to be kept, big_trim) */
    if (big_oversized(xs, sizeof(mim_val) + payload_bytes(dt, total))) return NULL;
#endif
    xs = grow_owned(xs, total);
    char *d = (char *)xs->data;
    if (before > 0 && len > 0) memmove(d + (size_t)before * es, d, (size_t)len * es);
    int64_t at = 0;
    for (int64_t p = 0; p < np; p++) {
        if (p == best) {
            at += len;
            continue;
        }
        if (ps[p].kind == 3) {
            if (dt == MIM_U8) {
                if (ps[p].n < 0 || ps[p].n > 255) mim_byte_fail(ps[p].n, at, NULL);
                ((uint8_t *)d)[at] = (uint8_t)ps[p].n;
            } else
                ((int64_t *)d)[at] = ps[p].n;
            at++;
            continue;
        }
        if (ps[p].kind == 4) {
            ps[p].xs = (mim_val *)(void *)(d + (size_t)at * es);
            at += ps[p].n;
            continue;
        }
        mim_val *ys = ps[p].xs;
        int64_t ylen = dim_of(ys, 0), n = ps[p].n, k = count_size(n), lo = 0, m = ylen;
        if (k > ylen) k = ylen;
        if (ps[p].kind == 1) {
            lo = n >= 0 ? 0 : ylen - k;
            m = k;
        } else if (ps[p].kind == 2) {
            lo = n >= 0 ? k : 0;
            m = ylen - k;
        }
        if (ys->rank == 1 && ys->dtype == dt) memcpy(d + (size_t)at * es, (char *)ys->data + (size_t)lo * es, (size_t)m * es);
        else
            for (int64_t j = 0; j < m; j++) {
                int64_t x = geti(ys, lo + j);
                if (dt == MIM_U8) {
                    if (x < 0 || x > 255) mim_byte_fail(x, at + j, NULL);
                    ((uint8_t *)d)[at + j] = (uint8_t)x;
                } else
                    ((int64_t *)d)[at + j] = x;
            }
        at += m;
    }
    join_release(ps, np, best);
#if defined(MIM_VM)
    /* (its pages past the join, when it was a block kept from a bigger
     * list: kept apart for the next one, big_trim) */
    size_t kept = big_trim(xs, sizeof(mim_val) + payload_bytes(dt, total));
    if (kept) xs->desc = (const mim_desc *)(uintptr_t)(kept - sizeof(mim_val));
#endif
    return xs;
}

mim_val *mim_join_i64(mim_piece *ps, int64_t np) {
    mim_val *r = alloc(MIM_I64, 1, join_len(ps, np));
    join_fill(ps, np, r);
    return r;
}

/* The same with a list handed over (kind 5): the compiled code calls these
 * only for such a join, so a join made at each step of a loop pays nothing
 * for them (`bwt`'s 1.2 million joins: +4.8% instructions when every join
 * looked for one) */
mim_val *mim_join_u8(mim_piece *ps, int64_t np);
mim_val *mim_join_i64_own(mim_piece *ps, int64_t np) {
    mim_val *o = join_own(ps, np, MIM_I64);
    if (o) return o;
    mim_val *r = mim_join_i64(ps, np);
    join_release(ps, np, -1);
    return r;
}
mim_val *mim_join_u8_own(mim_piece *ps, int64_t np) {
    mim_val *o = join_own(ps, np, MIM_U8);
    if (o) return o;
    mim_val *r = mim_join_u8(ps, np);
    join_release(ps, np, -1);
    return r;
}

/* the same of bytes (a binary built, `let b: [u8] = [x, y]`): each number
 * a byte, else the program stops; each list's elements copied in */
void mim_byte_fail(int64_t v, int64_t i, const char *at) __attribute__((noreturn));
mim_val *mim_join_u8(mim_piece *ps, int64_t np) {
    mim_val *r = alloc(MIM_U8, 1, join_len(ps, np));
    uint8_t *out = (uint8_t *)r->data;
    int64_t at = 0;
    for (int64_t p = 0; p < np; p++) {
        if (ps[p].kind == 3) {
            if (ps[p].n < 0 || ps[p].n > 255) mim_byte_fail(ps[p].n, at, NULL);
            out[at++] = (uint8_t)ps[p].n;
            continue;
        }
        if (ps[p].kind == 4) {
            ps[p].xs = (mim_val *)(void *)(out + at);
            at += ps[p].n;
            continue;
        }
        mim_val *xs = ps[p].xs;
        int64_t len = dim_of(xs, 0);
        if (xs->dtype == MIM_U8) memcpy(out + at, xs->data, (size_t)len);
        else
            for (int64_t j = 0; j < len; j++) {
                int64_t x = geti(xs, j);
                if (x < 0 || x > 255) mim_byte_fail(x, at + j, NULL);
                out[at + j] = (uint8_t)x;
            }
        at += len;
    }
    return r;
}

/* the elements of `xs`, a list given as bytes, written as bytes at `dst`
 * (a binary built with a list that is not bytes): each checked */
void mim_bytes_into(mim_val *xs, uint8_t *dst) {
    int64_t len = dim_of(xs, 0);
    for (int64_t j = 0; j < len; j++) {
        int64_t x = geti(xs, j);
        if (x < 0 || x > 255) mim_byte_fail(x, j, NULL);
        dst[j] = (uint8_t)x;
    }
}

/* `n` elements of a list given as bytes from `at` (a view's bytes in a
 * join, the list not of bytes), each checked to be one */
void mim_bytes_part_into(mim_val *xs, int64_t at, int64_t n, uint8_t *dst) {
    for (int64_t j = 0; j < n; j++) {
        int64_t x = geti(xs, at + j);
        if (x < 0 || x > 255) mim_byte_fail(x, j, NULL);
        dst[j] = (uint8_t)x;
    }
}

/* the same list made in `buf`, a stack block of `cap` numbers (escape
 * analysis: a list that stays in its function), laid out as a list on the
 * heap with its count immortal; a longer one is made on the heap */
mim_val *mim_join_i64_into(mim_piece *ps, int64_t np, void *buf, int64_t cap) {
    int64_t total = join_len(ps, np);
    if (total > cap) return mim_join_i64(ps, np);
    mim_val *r = (mim_val *)buf;
    r->rc = MIM_IMMORTAL;
    r->dtype = MIM_I64;
    r->rank = 1;
    r->len = total;
    r->desc = NULL;
    join_fill(ps, np, r);
    return r;
}

static mim_val *concat_shaped(mim_val *xs, mim_val *ys, int64_t axis);

mim_val *mim_std_concat(mim_val *xs, mim_val *ys) {
    need(xs, "concat");
    need(ys, "concat");
    if (is_str(xs) && is_str(ys)) {
        mim_val *r = alloc(MIM_CHAR, 1, xs->len + ys->len);
        memcpy(r->data, xs->data, (size_t)xs->len);
        memcpy((char *)r->data + xs->len, ys->data, (size_t)ys->len);
        ((char *)r->data)[xs->len + ys->len] = 0;
        return r;
    }
    /* matrices made by `⥊`: joined by rows (axis 0) */
    if (xs->rank >= 2 || ys->rank >= 2) return concat_shaped(xs, ys, 0);
    if (u8_i64_pair(xs, ys)) return concat_u8_i64(xs, ys);
    /* two arrays of the same plain element type (bytes, numbers): one copy */
    if (xs->rank == 1 && ys->rank == 1 && xs->dtype == ys->dtype && !IS_HANDLES(xs)) {
        size_t es = elsize(xs->dtype);
        mim_val *r = alloc(xs->dtype, 1, xs->len + ys->len);
        memcpy(r->data, xs->data, (size_t)xs->len * es);
        memcpy((char *)r->data + (size_t)xs->len * es, ys->data, (size_t)ys->len * es);
        return r;
    }
    int64_t n = xs->rank == 0 ? 1 : xs->len, m = ys->rank == 0 ? 1 : ys->len;
    mim_val **tmp = (mim_val **)malloc(sizeof(mim_val *) * (size_t)(n + m + 1));
    for (int64_t i = 0; i < n; i++) tmp[i] = xs->rank == 0 ? (mim_retain(xs), xs) : scalar_at(xs, i);
    for (int64_t i = 0; i < m; i++) tmp[n + i] = ys->rank == 0 ? (mim_retain(ys), ys) : scalar_at(ys, i);
    mim_val *r = n + m == 0 ? alloc(MIM_I64, 1, 0) : list_take(n + m, tmp);
    free(tmp);
    return r;
}

/* concat along an axis of arrays the runtime knows the shape of (made by
 * `⥊`): their shapes agree on every other axis, and one of a rank less is
 * one cell along it (a row added to a matrix, `concat(m, row)`) */
static mim_val *concat_shaped(mim_val *xs, mim_val *ys, int64_t axis) {
    char buf[240], sa[80], sb[80];
    int r = xs->rank > ys->rank ? xs->rank : ys->rank;
    if (r < 1) r = 1;
    if (axis < 0 || axis >= r) {
        snprintf(buf, sizeof buf, "concat: axis %lld, but the arrays have %d axes (0 to %d)", (long long)axis, r, r - 1);
        mim_panic(buf);
    }
    if (IS_HANDLES(xs) || IS_HANDLES(ys) || xs->dtype == MIM_CHAR || ys->dtype == MIM_CHAR) mim_panic("concat: joining along an axis takes arrays of numbers");
    if (r > 16) mim_panic("concat: more than 16 axes");
    int64_t da[16], db[16];
    const mim_val *vs[2] = {xs, ys};
    int64_t *ds[2] = {da, db};
    for (int s = 0; s < 2; s++) {
        const mim_val *v = vs[s];
        if (v->rank == r) {
            for (int k = 0; k < r; k++) ds[s][k] = dim_of(v, k);
        } else if (v->rank == r - 1) {
            /* one cell along the axis */
            for (int k = 0, j = 0; k < r; k++) ds[s][k] = k == axis ? 1 : dim_of(v, j++);
        } else {
            fmt_shape(sa, sizeof sa, xs);
            fmt_shape(sb, sizeof sb, ys);
            snprintf(buf, sizeof buf, "concat: shapes %s and %s cannot be joined (their ranks differ by more than one)", sa, sb);
            mim_panic(buf);
        }
    }
    for (int k = 0; k < r; k++)
        if (k != axis && da[k] != db[k]) {
            fmt_shape(sa, sizeof sa, xs);
            fmt_shape(sb, sizeof sb, ys);
            snprintf(buf, sizeof buf, "concat: along axis %lld, shapes %s and %s must agree on every other axis (axis %d: %lld and %lld)", (long long)axis, sa, sb, k, (long long)da[k], (long long)db[k]);
            mim_panic(buf);
        }
    int dt = xs->dtype == ys->dtype ? xs->dtype : join_dtype(xs->dtype, ys->dtype);
    int64_t dims[16];
    for (int k = 0; k < r; k++) dims[k] = k == axis ? da[k] + db[k] : da[k];
    mim_val *out = alloc_shaped(dt, r, dims);
    int64_t outer = 1, ia = 1, ib = 1;
    for (int k = 0; k < axis; k++) outer *= dims[k];
    for (int k = (int)axis; k < r; k++) {
        ia *= da[k];
        ib *= db[k];
    }
    size_t es = elsize(dt);
    int64_t o = 0;
    for (int64_t q = 0; q < outer; q++) {
        const mim_val *srcs[2] = {xs, ys};
        int64_t ns[2] = {ia, ib};
        for (int s = 0; s < 2; s++) {
            const mim_val *v = srcs[s];
            int64_t n = ns[s], from = q * n;
            if (v->dtype == dt) {
                memcpy((char *)out->data + (size_t)o * es, (const char *)v->data + (size_t)from * es, (size_t)n * es);
            } else if (IS_FLOAT(dt)) {
                for (int64_t i = 0; i < n; i++) setf(out, o + i, getf(v, from + i));
            } else {
                for (int64_t i = 0; i < n; i++) seti(out, o + i, geti(v, from + i));
            }
            o += n;
        }
    }
    return out;
}

/* concat(xs, ys, axis: k): along axis 0 as concat does; along another of
 * matrices made by `⥊`, or of lists of rows (each pair of rows joined) */
mim_val *mim_std___concat_axis(mim_val *xs, mim_val *ys, mim_val *axisv) {
    need(xs, "concat");
    need(ys, "concat");
    int64_t axis = int_arg(axisv, "concat");
    if (xs->rank >= 2 || ys->rank >= 2) return concat_shaped(xs, ys, axis);
    if (axis == 0) return mim_std_concat(xs, ys);
    char buf[200];
    if (axis > 0 && xs->rank == 1 && ys->rank == 1 && IS_HANDLES(xs) && IS_HANDLES(ys)) {
        if (xs->len != ys->len) {
            snprintf(buf, sizeof buf, "concat: along axis %lld both sides need as many rows (%lld and %lld)", (long long)axis, (long long)xs->len, (long long)ys->len);
            mim_panic(buf);
        }
        mim_val *sub = mim_int(axis - 1);
        mim_val **tmp = (mim_val **)malloc(sizeof(mim_val *) * (size_t)(xs->len + 1));
        for (int64_t i = 0; i < xs->len; i++) {
            mim_val *a = scalar_at(xs, i), *b = scalar_at(ys, i);
            tmp[i] = mim_std___concat_axis(a, b, sub);
            mim_release(a);
            mim_release(b);
        }
        mim_release(sub);
        mim_val *r = xs->len == 0 ? alloc(MIM_I64, 1, 0) : list_take(xs->len, tmp);
        free(tmp);
        return r;
    }
    snprintf(buf, sizeof buf, "concat: a list has one axis, 0; axis %lld needs a matrix (made by ⥊, or a list of rows)", (long long)axis);
    mim_panic(buf);
    return NULL;
}

static int cmp_vals(const mim_val *a, const mim_val *b) {
    if (is_str(a) && is_str(b)) {
        int64_t n = a->len < b->len ? a->len : b->len;
        int c = memcmp(a->data, b->data, (size_t)n);
        return c ? c : (a->len > b->len) - (a->len < b->len);
    }
    if (a->rank == 0 && b->rank == 0 && IS_NUMDT(a->dtype) && IS_NUMDT(b->dtype)) {
        if (IS_FLOAT(a->dtype) || IS_FLOAT(b->dtype)) {
            double x = getf(a, 0), y = getf(b, 0);
            return (x > y) - (x < y);
        }
        int64_t x = geti(a, 0), y = geti(b, 0);
        return (x > y) - (x < y);
    }
    mim_panic("sort: elements must be numbers or strings");
    return 0;
}

static int cmp_handles(const void *x, const void *y) { return cmp_vals(*(mim_val *const *)x, *(mim_val *const *)y); }

/* ---- sorting numbers: a parallel LSD radix sort ----------------------------
 * Keys are unsigned 64-bit images of the values that sort in the same order
 * (signed integers: flip the sign bit; floats: flip every bit of negatives,
 * the sign bit of the rest). One pass per byte that differs between keys:
 * each chunk counts its bytes, the counts become each chunk's write offsets,
 * and each chunk scatters its keys there — stable, and the same for any
 * number of threads. */

typedef struct {
    uint64_t *src, *dst;
    int64_t grain;
    int shift;
    int64_t *hist; /* 256 per chunk */
} radix_job;

static void radix_count(void *c, int64_t lo, int64_t hi) {
    radix_job *r = (radix_job *)c;
    for (int64_t start = lo; start < hi; start += r->grain) { /* whole chunks, even when run in one call */
        int64_t end = start + r->grain < hi ? start + r->grain : hi;
        int64_t *h = r->hist + (start / r->grain) * 256;
        memset(h, 0, 256 * sizeof(int64_t));
        for (int64_t i = start; i < end; i++) h[(r->src[i] >> r->shift) & 255]++;
    }
}

static void radix_scatter(void *c, int64_t lo, int64_t hi) {
    radix_job *r = (radix_job *)c;
    for (int64_t start = lo; start < hi; start += r->grain) {
        int64_t end = start + r->grain < hi ? start + r->grain : hi;
        int64_t *h = r->hist + (start / r->grain) * 256;
        for (int64_t i = start; i < end; i++) {
            uint64_t v = r->src[i];
            r->dst[h[(v >> r->shift) & 255]++] = v;
        }
    }
}

static void radix_sort_keys(uint64_t *a, int64_t n) {
    if (n < 2) return;
    /* a few keys (a median of 9, per pixel): an insertion sort, with no
     * buffers to allocate and clear */
    if (n <= 64) {
        for (int64_t i = 1; i < n; i++) {
            uint64_t t = a[i];
            int64_t j = i - 1;
            while (j >= 0 && a[j] > t) {
                a[j + 1] = a[j];
                j--;
            }
            a[j + 1] = t;
        }
        return;
    }
    uint64_t diff = 0;
    for (int64_t i = 1; i < n; i++) diff |= a[i] ^ a[0];
    if (!diff) return;
    int64_t grain = n / ((int64_t)g_nthreads * 4);
    if (grain < 65536) grain = 65536;
    int64_t chunks = (n + grain - 1) / grain;
    uint64_t *tmp = (uint64_t *)malloc(sizeof(uint64_t) * (size_t)n);
    int64_t *hist = (int64_t *)malloc(sizeof(int64_t) * 256 * (size_t)chunks);
    if (!tmp || !hist) mim_panic("out of memory");
    radix_job r = {a, tmp, grain, 0, hist};
    for (int shift = 0; shift < 64; shift += 8) {
        if (((diff >> shift) & 255) == 0) continue; /* every key has the same byte here */
        r.shift = shift;
        parallel_for_grain(n, grain, radix_count, &r);
        int64_t at = 0;
        for (int d = 0; d < 256; d++)
            for (int64_t ch = 0; ch < chunks; ch++) {
                int64_t k = hist[ch * 256 + d];
                hist[ch * 256 + d] = at;
                at += k;
            }
        parallel_for_grain(n, grain, radix_scatter, &r);
        uint64_t *t = r.src;
        r.src = r.dst;
        r.dst = t;
    }
    if (r.src != a) memcpy(a, r.src, sizeof(uint64_t) * (size_t)n);
    free(tmp);
    free(hist);
}

/* A few numbers on the caller's stack (compiled `sort(⍳ 9 ¨ f)[4]`),
 * sorted in place, as sort() orders them. Up to 16: Batcher's odd-even
 * merge network for 16 with the comparators reaching past n left out (the
 * places past n would hold the largest number and never move), each a
 * minimum and a maximum with no branch: a sudoku's 9 shuffled numbers in a
 * quarter of an insertion sort's time, whose branches guess wrong on them */
#define SN(i, j) { int64_t x_ = a[i], y_ = a[j]; a[i] = x_ < y_ ? x_ : y_; a[j] = x_ < y_ ? y_ : x_; }
void mim_sort_i64_small(int64_t *a, int64_t n) {
    switch (n) {
    case 2: SN(0,1) return;
    case 3: SN(0,1) SN(0,2) SN(1,2) SN(1,2) SN(1,2) return;
    case 4: SN(0,1) SN(2,3) SN(0,2) SN(1,3) SN(1,2) SN(1,2) SN(1,2) return;
    case 5: SN(0,1) SN(2,3) SN(0,2) SN(1,3) SN(1,2) SN(0,4) SN(2,4) SN(1,2) SN(3,4) SN(2,4) SN(1,2) SN(3,4) return;
    case 6: SN(0,1) SN(2,3) SN(0,2) SN(1,3) SN(1,2) SN(4,5) SN(0,4) SN(2,4) SN(1,5) SN(3,5) SN(1,2) SN(3,4) SN(2,4) SN(3,5) SN(1,2) SN(3,4) return;
    case 7: SN(0,1) SN(2,3) SN(0,2) SN(1,3) SN(1,2) SN(4,5) SN(4,6) SN(5,6) SN(0,4) SN(2,6) SN(2,4) SN(1,5) SN(3,5) SN(1,2) SN(3,4) SN(5,6) SN(2,4) SN(3,5) SN(1,2) SN(3,4) SN(5,6) return;
    case 8: SN(0,1) SN(2,3) SN(0,2) SN(1,3) SN(1,2) SN(4,5) SN(6,7) SN(4,6) SN(5,7) SN(5,6) SN(0,4) SN(2,6) SN(2,4) SN(1,5) SN(3,7) SN(3,5) SN(1,2) SN(3,4) SN(5,6) SN(2,4) SN(3,5) SN(1,2) SN(3,4) SN(5,6) return;
    case 9: SN(0,1) SN(2,3) SN(0,2) SN(1,3) SN(1,2) SN(4,5) SN(6,7) SN(4,6) SN(5,7) SN(5,6) SN(0,4) SN(2,6) SN(2,4) SN(1,5) SN(3,7) SN(3,5) SN(1,2) SN(3,4) SN(5,6) SN(0,8) SN(4,8) SN(2,4) SN(6,8) SN(3,5) SN(1,2) SN(3,4) SN(5,6) SN(7,8) return;
    case 10: SN(0,1) SN(2,3) SN(0,2) SN(1,3) SN(1,2) SN(4,5) SN(6,7) SN(4,6) SN(5,7) SN(5,6) SN(0,4) SN(2,6) SN(2,4) SN(1,5) SN(3,7) SN(3,5) SN(1,2) SN(3,4) SN(5,6) SN(8,9) SN(0,8) SN(4,8) SN(2,4) SN(6,8) SN(1,9) SN(5,9) SN(3,5) SN(7,9) SN(1,2) SN(3,4) SN(5,6) SN(7,8) return;
    case 11: SN(0,1) SN(2,3) SN(0,2) SN(1,3) SN(1,2) SN(4,5) SN(6,7) SN(4,6) SN(5,7) SN(5,6) SN(0,4) SN(2,6) SN(2,4) SN(1,5) SN(3,7) SN(3,5) SN(1,2) SN(3,4) SN(5,6) SN(8,9) SN(8,10) SN(9,10) SN(9,10) SN(0,8) SN(4,8) SN(2,10) SN(6,10) SN(2,4) SN(6,8) SN(1,9) SN(5,9) SN(3,5) SN(7,9) SN(1,2) SN(3,4) SN(5,6) SN(7,8) SN(9,10) return;
    case 12: SN(0,1) SN(2,3) SN(0,2) SN(1,3) SN(1,2) SN(4,5) SN(6,7) SN(4,6) SN(5,7) SN(5,6) SN(0,4) SN(2,6) SN(2,4) SN(1,5) SN(3,7) SN(3,5) SN(1,2) SN(3,4) SN(5,6) SN(8,9) SN(10,11) SN(8,10) SN(9,11) SN(9,10) SN(9,10) SN(0,8) SN(4,8) SN(2,10) SN(6,10) SN(2,4) SN(6,8) SN(1,9) SN(5,9) SN(3,11) SN(7,11) SN(3,5) SN(7,9) SN(1,2) SN(3,4) SN(5,6) SN(7,8) SN(9,10) return;
    case 13: SN(0,1) SN(2,3) SN(0,2) SN(1,3) SN(1,2) SN(4,5) SN(6,7) SN(4,6) SN(5,7) SN(5,6) SN(0,4) SN(2,6) SN(2,4) SN(1,5) SN(3,7) SN(3,5) SN(1,2) SN(3,4) SN(5,6) SN(8,9) SN(10,11) SN(8,10) SN(9,11) SN(9,10) SN(8,12) SN(10,12) SN(9,10) SN(11,12) SN(0,8) SN(4,12) SN(4,8) SN(2,10) SN(6,10) SN(2,4) SN(6,8) SN(10,12) SN(1,9) SN(5,9) SN(3,11) SN(7,11) SN(3,5) SN(7,9) SN(1,2) SN(3,4) SN(5,6) SN(7,8) SN(9,10) SN(11,12) return;
    case 14: SN(0,1) SN(2,3) SN(0,2) SN(1,3) SN(1,2) SN(4,5) SN(6,7) SN(4,6) SN(5,7) SN(5,6) SN(0,4) SN(2,6) SN(2,4) SN(1,5) SN(3,7) SN(3,5) SN(1,2) SN(3,4) SN(5,6) SN(8,9) SN(10,11) SN(8,10) SN(9,11) SN(9,10) SN(12,13) SN(8,12) SN(10,12) SN(9,13) SN(11,13) SN(9,10) SN(11,12) SN(0,8) SN(4,12) SN(4,8) SN(2,10) SN(6,10) SN(2,4) SN(6,8) SN(10,12) SN(1,9) SN(5,13) SN(5,9) SN(3,11) SN(7,11) SN(3,5) SN(7,9) SN(11,13) SN(1,2) SN(3,4) SN(5,6) SN(7,8) SN(9,10) SN(11,12) return;
    case 15: SN(0,1) SN(2,3) SN(0,2) SN(1,3) SN(1,2) SN(4,5) SN(6,7) SN(4,6) SN(5,7) SN(5,6) SN(0,4) SN(2,6) SN(2,4) SN(1,5) SN(3,7) SN(3,5) SN(1,2) SN(3,4) SN(5,6) SN(8,9) SN(10,11) SN(8,10) SN(9,11) SN(9,10) SN(12,13) SN(12,14) SN(13,14) SN(8,12) SN(10,14) SN(10,12) SN(9,13) SN(11,13) SN(9,10) SN(11,12) SN(13,14) SN(0,8) SN(4,12) SN(4,8) SN(2,10) SN(6,14) SN(6,10) SN(2,4) SN(6,8) SN(10,12) SN(1,9) SN(5,13) SN(5,9) SN(3,11) SN(7,11) SN(3,5) SN(7,9) SN(11,13) SN(1,2) SN(3,4) SN(5,6) SN(7,8) SN(9,10) SN(11,12) SN(13,14) return;
    case 16: SN(0,1) SN(2,3) SN(0,2) SN(1,3) SN(1,2) SN(4,5) SN(6,7) SN(4,6) SN(5,7) SN(5,6) SN(0,4) SN(2,6) SN(2,4) SN(1,5) SN(3,7) SN(3,5) SN(1,2) SN(3,4) SN(5,6) SN(8,9) SN(10,11) SN(8,10) SN(9,11) SN(9,10) SN(12,13) SN(14,15) SN(12,14) SN(13,15) SN(13,14) SN(8,12) SN(10,14) SN(10,12) SN(9,13) SN(11,15) SN(11,13) SN(9,10) SN(11,12) SN(13,14) SN(0,8) SN(4,12) SN(4,8) SN(2,10) SN(6,14) SN(6,10) SN(2,4) SN(6,8) SN(10,12) SN(1,9) SN(5,13) SN(5,9) SN(3,11) SN(7,15) SN(7,11) SN(3,5) SN(7,9) SN(11,13) SN(1,2) SN(3,4) SN(5,6) SN(7,8) SN(9,10) SN(11,12) SN(13,14) return;
    default: break;
    }
    for (int64_t i = 1; i < n; i++) {
        int64_t t = a[i], j = i - 1;
        while (j >= 0 && a[j] > t) {
            a[j + 1] = a[j];
            j--;
        }
        a[j + 1] = t;
    }
}
#undef SN
void mim_sort_f64_small(double *a, int64_t n) {
    /* the same keys as sort_numbers: order-preserving integers */
    uint64_t k[64];
    const uint64_t top = (uint64_t)1 << 63;
    for (int64_t i = 0; i < n; i++) {
        uint64_t b;
        memcpy(&b, &a[i], 8);
        k[i] = (b & top) ? ~b : b | top;
    }
    radix_sort_keys(k, n);
    for (int64_t i = 0; i < n; i++) {
        uint64_t b = (k[i] & top) ? k[i] & ~top : ~k[i];
        memcpy(&a[i], &b, 8);
    }
}

/* a sorted copy of a vector of numbers, bytes or bools; NULL for others */
static mim_val *sort_numbers(mim_val *xs) {
    int64_t n = xs->len;
    if (xs->dtype == MIM_I64 || xs->dtype == MIM_F64) {
        mim_val *r = alloc(xs->dtype, 1, n);
        uint64_t *k = (uint64_t *)r->data;
        memcpy(k, xs->data, sizeof(uint64_t) * (size_t)n);
        const uint64_t top = (uint64_t)1 << 63;
        if (xs->dtype == MIM_I64 && n <= 64) {
            /* a few (a sudoku's row of 9): compared as they are */
            mim_sort_i64_small((int64_t *)k, n);
        } else if (xs->dtype == MIM_I64) {
            for (int64_t i = 0; i < n; i++) k[i] ^= top;
            radix_sort_keys(k, n);
            for (int64_t i = 0; i < n; i++) k[i] ^= top;
        } else {
            for (int64_t i = 0; i < n; i++) k[i] = (k[i] & top) ? ~k[i] : k[i] | top;
            radix_sort_keys(k, n);
            for (int64_t i = 0; i < n; i++) k[i] = (k[i] & top) ? k[i] & ~top : ~k[i];
        }
        return r;
    }
    if (IS_SIZED(xs->dtype)) { /* i8 … u64: as keys that keep their order, radix sorted */
        const uint64_t top = (uint64_t)1 << 63;
        uint64_t flip = dt_unsigned(xs->dtype) ? 0 : top;
        uint64_t *k = (uint64_t *)malloc(sizeof(uint64_t) * (size_t)(n ? n : 1));
        for (int64_t i = 0; i < n; i++) k[i] = (uint64_t)geti(xs, i) ^ flip;
        radix_sort_keys(k, n);
        mim_val *r = alloc(xs->dtype, 1, n);
        for (int64_t i = 0; i < n; i++) seti(r, i, (int64_t)(k[i] ^ flip));
        free(k);
        return r;
    }
    if (xs->dtype == MIM_U8 || xs->dtype == MIM_BOOL) { /* counting */
        int64_t count[256] = {0};
        const uint8_t *s = (const uint8_t *)xs->data;
        for (int64_t i = 0; i < n; i++) count[s[i]]++;
        mim_val *r = alloc(xs->dtype, 1, n);
        uint8_t *d = (uint8_t *)r->data;
        for (int v = 0; v < 256; v++)
            for (int64_t c = 0; c < count[v]; c++) *d++ = (uint8_t)v;
        return r;
    }
    return NULL;
}

/* sort(xs): ascending; numbers or strings (stable for equal elements) */
mim_val *mim_std_sort(mim_val *xs) {
    need(xs, "sort");
    if (xs->rank >= 2) mim_panic("sort: expected a list, found a matrix");
    if (xs->rank == 0) {
        mim_retain(xs);
        return xs;
    }
    mim_val *fast = sort_numbers(xs);
    if (fast) return fast;
    int64_t n = xs->len;
    mim_val **tmp = (mim_val **)malloc(sizeof(mim_val *) * (size_t)(n + 1));
    for (int64_t i = 0; i < n; i++) tmp[i] = scalar_at(xs, i);
    /* insertion-merge: qsort is not stable, so sort indices by (value, position) */
    for (int64_t w = 1; w < n; w *= 2) {
        mim_val **out = (mim_val **)malloc(sizeof(mim_val *) * (size_t)n);
        for (int64_t lo = 0; lo < n; lo += 2 * w) {
            int64_t mid = lo + w < n ? lo + w : n, hi = lo + 2 * w < n ? lo + 2 * w : n;
            int64_t i = lo, j = mid, k = lo;
            while (i < mid && j < hi) out[k++] = cmp_handles(&tmp[j], &tmp[i]) < 0 ? tmp[j++] : tmp[i++];
            while (i < mid) out[k++] = tmp[i++];
            while (j < hi) out[k++] = tmp[j++];
        }
        free(tmp);
        tmp = out;
    }
    mim_val *r = n == 0 ? alloc(MIM_I64, 1, 0) : list_take(n, tmp);
    free(tmp);
    return r;
}

/* ==== text algorithms ====================================================== */

/* The code points of a text, split as chars() splits it and read as
 * char_code() reads one; gives how many. */
static int64_t lev_codes(const unsigned char *a, int64_t n, uint32_t *out) {
    int64_t k = 0;
    for (int64_t i = 0; i < n; k++) {
        uint32_t c = a[i];
        int64_t len = c >= 0xF0 ? 4 : c >= 0xE0 ? 3 : c >= 0xC0 ? 2 : 1;
        if (len > n - i) len = n - i;
        int more = c < 0x80 ? 0 : c < 0xE0 ? 1 : c < 0xF0 ? 2 : 3;
        if (more) c &= 0x3F >> more;
        for (int64_t j = 1; j <= more && j < len; j++) c = c << 6 | (a[i + j] & 0x3F);
        out[k] = c;
        i += len;
    }
    return k;
}

/* text::distance's work (runtime/text.mim): the Levenshtein distance over
 * code points, a row at a time in one buffer (the cell above-left kept
 * at hand); small texts on the stack. */
mim_val *mim_std_text_lev(mim_val *av, mim_val *bv) {
    const unsigned char *a = (const unsigned char *)str_arg(av, "text::distance");
    const unsigned char *b = (const unsigned char *)str_arg(bv, "text::distance");
    int64_t na = av->len, nb = bv->len;
    uint32_t xs_s[256], ys_s[256];
    int64_t row_s[257];
    uint32_t *xs = na <= 256 ? xs_s : (uint32_t *)malloc(sizeof(uint32_t) * (size_t)na);
    uint32_t *ys = nb <= 256 ? ys_s : (uint32_t *)malloc(sizeof(uint32_t) * (size_t)nb);
    int64_t *row = nb <= 256 ? row_s : (int64_t *)malloc(sizeof(int64_t) * (size_t)(nb + 1));
    if (!xs || !ys || !row) mim_panic("text::distance: out of memory");
    int64_t n = lev_codes(a, na, xs), m = lev_codes(b, nb, ys);
    for (int64_t j = 0; j <= m; j++) row[j] = j;
    for (int64_t i = 1; i <= n; i++) {
        uint32_t c = xs[i - 1];
        int64_t diag = row[0], left = i;
        row[0] = i;
        for (int64_t j = 1; j <= m; j++) {
            int64_t up = row[j];
            int64_t v = diag + (c != ys[j - 1]);
            if (up + 1 < v) v = up + 1;
            if (left + 1 < v) v = left + 1;
            row[j] = v;
            diag = up;
            left = v;
        }
    }
    int64_t d = row[m];
    if (xs != xs_s) free(xs);
    if (ys != ys_s) free(ys);
    if (row != row_s) free(row);
    return mim_int(d);
}

/* ==== graphs =============================================================== */

/* An i64 list argument of graph::… (an empty list of any kind passes). */
static const int64_t *graph_ints(const mim_val *xs, const char *fn, const char *what) {
    need(xs, fn);
    if (xs->rank == 1 && xs->len == 0) return NULL;
    if (xs->rank != 1 || xs->dtype != MIM_I64) {
        char buf[160];
        snprintf(buf, sizeof buf, "%s: expected %s to be a list of whole numbers, found %s", fn, what, dtname(xs));
        mim_panic(buf);
    }
    return (const int64_t *)xs->data;
}

/* graph::topo's work (runtime/graph.mim): Kahn's algorithm, nodes with
 * nothing left before them taken first come first served, from the
 * smallest; a node's edges in their order in the lists. Gives the order,
 * short of n nodes when the edges make a cycle. An edge from outside
 * 0 … n - 1 leads nowhere but still counts against the node it goes to. */
mim_val *mim_std_graph_kahn(mim_val *nv, mim_val *from_v, mim_val *to_v) {
    const char *fn = "graph::topo";
    int64_t n = int_arg(nv, fn);
    if (n < 0) mim_panic("graph::topo: the number of nodes is negative");
    const int64_t *from = graph_ints(from_v, fn, "from"), *to = graph_ints(to_v, fn, "to");
    int64_t m = from_v->len;
    if (to_v->len != m) {
        char buf[160];
        snprintf(buf, sizeof buf, "graph::topo: %lld edges start in `from` but %lld end in `to`", (long long)m, (long long)to_v->len);
        mim_panic(buf);
    }
    for (int64_t e = 0; e < m; e++)
        if (to[e] < 0 || to[e] >= n) {
            char buf[160];
            snprintf(buf, sizeof buf, "graph::topo: edge %lld goes to %lld, not a node 0 … %lld", (long long)e, (long long)to[e], (long long)(n - 1));
            mim_panic(buf);
        }
    /* the edges leaving each node (counting sort by start, stable) and
     * the in-degrees */
    int64_t *first = (int64_t *)calloc((size_t)n + 1, sizeof(int64_t));
    int64_t *adj = (int64_t *)malloc(sizeof(int64_t) * (size_t)(m + 1));
    int64_t *indeg = (int64_t *)calloc((size_t)n + 1, sizeof(int64_t));
    int64_t *order = (int64_t *)malloc(sizeof(int64_t) * (size_t)(n + 1));
    if (!first || !adj || !indeg || !order) mim_panic("graph::topo: out of memory");
    for (int64_t e = 0; e < m; e++) {
        indeg[to[e]]++;
        if (from[e] >= 0 && from[e] < n) first[from[e] + 1]++;
    }
    for (int64_t v = 0; v < n; v++) first[v + 1] += first[v];
    {
        int64_t *at = (int64_t *)malloc(sizeof(int64_t) * (size_t)(n + 1));
        if (!at) mim_panic("graph::topo: out of memory");
        memcpy(at, first, sizeof(int64_t) * (size_t)n);
        for (int64_t e = 0; e < m; e++)
            if (from[e] >= 0 && from[e] < n) adj[at[from[e]]++] = to[e];
        free(at);
    }
    int64_t tail = 0;
    for (int64_t v = 0; v < n; v++)
        if (indeg[v] == 0) order[tail++] = v;
    for (int64_t head = 0; head < tail; head++) {
        int64_t u = order[head];
        for (int64_t i = first[u]; i < first[u + 1]; i++) {
            int64_t v = adj[i];
            if (--indeg[v] == 0) order[tail++] = v;
        }
    }
    mim_val *r = alloc(MIM_I64, 1, tail);
    if (tail) memcpy(r->data, order, sizeof(int64_t) * (size_t)tail);
    free(first);
    free(adj);
    free(indeg);
    free(order);
    return r;
}

/* ==== maps ================================================================= */
/* MIM_MAP: a hash table kept in `desc`, each slot the whole entry (its key
 * and its value), with a byte a slot beside the table saying whether the
 * slot is taken, the kind of its key and five bits of its hash: a probe
 * reads the bytes (a small table, mostly cached) and only a slot whose
 * byte matches, so a lookup that finds its key reads one line of the table.
 * The entries' order (the order they were added in, which keys, values,
 * printing and iteration follow) is kept as the slots' positions in the
 * map's own words (`len` = capacity). An entry is named by its slot's
 * position. The key and value words are handles, except in a map compiled
 * code made with its key and value types known (`[i64: i64]`, `[str:
 * f64]`, …): there the side whose kind is not MK_BOXED holds the number
 * itself (an i64, an f64's bits, a bool as 0 or 1), nothing boxed per
 * entry. */

enum { MK_BOXED = 0, MK_I64 = 1, MK_F64 = 2, MK_BOOL = 3 };

typedef struct {
    int64_t count;  /* live entries (first: read as the map's length) */
    int64_t cap;    /* entry capacity */
    int64_t nslots; /* power of two ≥ 2 × cap */
    int64_t kinds;  /* the key's kind | the value's kind << 8 (MK_…) */
    /* the slots, `sw` words each, at a line's start: a key kept as a
     * number (sw 2) is its own word a probe compares: the key's word, the
     * value's word; any other key (sw 4): the word a probe compares
     * (SLOT_INT, a whole number key, itself; SLOT_F64, a float key, its
     * bits; SLOT_STR, a text key, its hash), the key's word, the value's
     * word, a word unused (two slots a line) */
    uint64_t *slot;
    uint8_t *ctrl; /* a byte a slot: 0 empty, else CTRL_TAKEN | its tag << 5 | 5 bits of its hash */
    int64_t sw;
} map_meta;

/* a slot's key, as the probe compares it (`tag`) */
#define SLOT_INT 1
#define SLOT_F64 2
#define SLOT_STR 3
#define CTRL_TAKEN 0x80

/* the byte of a slot with a key of this tag and hash */
static inline uint8_t ctrl_of(int64_t tag, uint64_t hh) { return (uint8_t)(CTRL_TAKEN | tag << 5 | (int64_t)(hh >> 59)); }

#define MAP_META(m) ((map_meta *)(void *)(m)->desc)

/* the hash of a whole-number key (as hash_val gives it for one boxed) */
static inline uint64_t hash_i64(int64_t k) {
    uint64_t x = (uint64_t)k + 0x9E3779B97F4A7C15ULL;
    x = (x ^ (x >> 30)) * 0xBF58476D1CE4E5B9ULL;
    x = (x ^ (x >> 27)) * 0x94D049BB133111EBULL;
    return x ^ (x >> 31);
}

/* the hash of a float key: −0.0 as 0.0 (the two are equal keys), its bits
 * mixed (a float's low bits are mostly zero: multiplied alone they gave
 * every small whole float the same slot) */
static inline uint64_t hash_f64(double d) {
    if (d == 0) d = 0;
    uint64_t x;
    memcpy(&x, &d, sizeof x);
    return hash_i64((int64_t)x);
}

static inline uint64_t hash_str(const char *p, int64_t n) {
    uint64_t h = 1469598103934665603ULL;
    for (int64_t i = 0; i < n; i++) h = (h ^ ((const unsigned char *)p)[i]) * 1099511628211ULL;
    return h;
}

static uint64_t hash_val(const mim_val *v) {
    if (!v) mim_panic("map key: missing value");
    if (is_str(v)) return hash_str((const char *)v->data, v->len);
    if (v->rank == 0 && (v->dtype == MIM_I64 || v->dtype == MIM_BOOL || v->dtype == MIM_CHAR || IS_INTDT(v->dtype)))
        return hash_i64(v->dtype == MIM_I64 ? *(const int64_t *)v->data : geti(v, 0)); /* (an i32 key equals the i64 of its value) */
    if (v->rank == 0 && IS_FLOAT(v->dtype)) return hash_f64(getf(v, 0)); /* (an f32 key hashes as its value) */
    char buf[128];
    snprintf(buf, sizeof buf, "map keys must be numbers, bools, chars or strings, found %s", dtname(v));
    mim_panic(buf);
    return 0;
}

static int vals_equal(const mim_val *a, const mim_val *b) {
    if (a == b) return 1;
    if (!a || !b) return 0;
    /* two whole numbers (a map's i64 keys): their values */
    if (a->dtype == MIM_I64 && b->dtype == MIM_I64 && a->rank == 0 && b->rank == 0) return *(const int64_t *)a->data == *(const int64_t *)b->data;
    if (is_str(a) || is_str(b)) return is_str(a) && is_str(b) && a->len == b->len && memcmp(a->data, b->data, (size_t)a->len) == 0;
    if (a->rank == 0 && b->rank == 0 && (IS_NUMDT(a->dtype) || a->dtype == MIM_CHAR) && (IS_NUMDT(b->dtype) || b->dtype == MIM_CHAR)) {
        if (IS_FLOAT(a->dtype) || IS_FLOAT(b->dtype)) return a->dtype == b->dtype && getf(a, 0) == getf(b, 0);
        return geti(a, 0) == geti(b, 0) && (a->dtype == MIM_CHAR) == (b->dtype == MIM_CHAR);
    }
    return 0;
}

/* ==== structural equality ================================================ */

static int map_equal(const mim_val *a, const mim_val *b);

/* Element i of an array as a comparable scalar: 0 = int, 1 = float, 2 = char. */
static int elem_num(const mim_val *v, int64_t i, int64_t *iv, double *fv) {
    if (IS_FLOAT(v->dtype)) { *fv = getf(v, i); return 1; }
    *iv = geti(v, i);
    *fv = (double)*iv;
    return v->dtype == MIM_CHAR ? 2 : 0;
}

/* `a == b` on whole values: numbers by value (1 == 1.0), strings and arrays
 * by length and elements, records/variants/tuples by type and fields, maps by
 * their key → value pairs (in any order), functions by identity. */
static int64_t cplx_equal(const mim_val *a, const mim_val *b);
int64_t mim_equal(const mim_val *a, const mim_val *b) {
    if (a == b) return 1;
    if (!a || !b) return 0;
    if (a->rank != b->rank) return 0;
    if (a->rank >= 2 && a->dtype != MIM_MAP && !same_shape(a, b)) return 0;
    if (a->dtype == MIM_FN || b->dtype == MIM_FN) return 0;
    if (a->dtype == MIM_MAP || b->dtype == MIM_MAP) return a->dtype == b->dtype && map_equal(a, b);
    if (a->dtype == MIM_OBJ && a->rank == 0) {
        if (b->dtype != MIM_OBJ || a->desc != b->desc || a->len != b->len) return 0;
        mim_val **x = (mim_val **)a->data, **y = (mim_val **)b->data;
        for (int64_t i = 0; i < a->len; i++) {
            if (slot_raw(a, i)) { /* the same type: the same layout */
                uint64_t p = ((const uint64_t *)a->data)[i], q = ((const uint64_t *)b->data)[i];
                if ((a->desc->fbits >> i) & 1 && !MIM_SLOT_U64(a->desc, i)) {
                    double u, w;
                    memcpy(&u, &p, sizeof u);
                    memcpy(&w, &q, sizeof w);
                    if (u != w) return 0;
                } else if (p != q) {
                    return 0;
                }
                continue;
            }
            if (!mim_equal(x[i], y[i])) return 0;
        }
        return 1;
    }
    if (b->dtype == MIM_OBJ && b->rank == 0) return 0;
    if (a->len != b->len) return 0;
    int ha = IS_HANDLES(a), hb = IS_HANDLES(b);
    if (ha || hb) {
        if (ha && hb) {
            mim_val **x = (mim_val **)a->data, **y = (mim_val **)b->data;
            for (int64_t i = 0; i < a->len; i++)
                if (!mim_equal(x[i], y[i])) return 0;
            return 1;
        }
        /* a list of handles against a flat array: compare element by element */
        for (int64_t i = 0; i < a->len; i++) {
            mim_val *ea = scalar_at(a, i), *eb = scalar_at(b, i);
            int eq = (int)mim_equal(ea, eb);
            mim_release(ea);
            mim_release(eb);
            if (!eq) return 0;
        }
        return 1;
    }
    if ((a->dtype == MIM_CHAR) != (b->dtype == MIM_CHAR)) return 0; /* text is not numbers */
    if (IS_CPLX(a->dtype) || IS_CPLX(b->dtype)) return cplx_equal(a, b); /* complex: both parts, by value */
    if (a->dtype == b->dtype && !IS_FLOAT(a->dtype))
        return memcmp(a->data, b->data, (size_t)a->len * elsize(a->dtype)) == 0;
    for (int64_t i = 0; i < a->len; i++) {
        int64_t xi, yi;
        double xf, yf;
        int ka = elem_num(a, i, &xi, &xf), kb = elem_num(b, i, &yi, &yf);
        if (ka == 1 || kb == 1 ? xf != yf : xi != yi) return 0;
    }
    return 1;
}

#define MAP_KK(meta) ((int)((meta)->kinds & 0xff))
#define MAP_VK(meta) ((int)(((meta)->kinds >> 8) & 0xff))
/* the slot of the i-th entry in order */
#define MAP_ENT(m, i) (((const int64_t *)(const void *)(m)->data)[i])
/* entry e's (a slot's) words: the probe's, the key's, the value's (the
 * first two the same word where sw is 2) */
#define MAP_W1(m, e) (MAP_META(m)->slot[MAP_META(m)->sw * (e)])
#define MAP_KW(m, e) (MAP_META(m)->slot[MAP_META(m)->sw * (e) + MAP_META(m)->sw / 2 - 1])
#define MAP_VW(m, e) (MAP_META(m)->slot[MAP_META(m)->sw * (e) + MAP_META(m)->sw / 2])

static int64_t map_ent(const mim_val *m, int64_t i) { return MAP_ENT(m, i); }

static mim_val *map_alloc_k(int64_t cap, int64_t kinds) {
    if (cap < 4) cap = 4;
    int64_t ns = 8;
    while (ns < 2 * cap) ns *= 2;
    mim_val *m = alloc(MIM_MAP, 0, cap);
    /* (a map's `len` stays 0 while it lives, its room is meta->cap: the
     * release walk then reads none of its words, which are not handles,
     * and map_dealloc_meta releases the keys and values that are) */
    m->len = 0;
    int64_t sw = (kinds & 0xff) == MK_BOXED ? 4 : 2;
    map_meta *meta = (map_meta *)calloc(1, sizeof(map_meta) + 64 + sw * sizeof(uint64_t) * (size_t)ns + (size_t)ns);
    if (!meta) mim_panic("out of memory");
    meta->cap = cap;
    meta->nslots = ns;
    meta->kinds = kinds;
    meta->sw = sw;
    meta->slot = (uint64_t *)(((uintptr_t)(meta + 1) + 63) & ~(uintptr_t)63);
    meta->ctrl = (uint8_t *)(meta->slot + sw * ns);
    m->desc = (const mim_desc *)(void *)meta;
    return m;
}

static mim_val *map_alloc(int64_t cap) { return map_alloc_k(cap, 0); }

/* a word of a map's entry as a value (owned): a number of its kind boxed,
 * a handle retained */
static mim_val *word_box(int kind, uint64_t w) {
    switch (kind) {
    case MK_I64: return mim_int((int64_t)w);
    case MK_F64: {
        double d;
        memcpy(&d, &w, sizeof d);
        return mim_float(d);
    }
    case MK_BOOL: return mim_bool((int64_t)w);
    default: {
        mim_val *v = (mim_val *)(uintptr_t)w;
        mim_retain(v);
        return v;
    }
    }
}

/* whether the value v can be kept as a word of this kind */
static int word_fits(int kind, const mim_val *v) {
    if (kind == MK_BOXED) return 1;
    if (!v || v->rank != 0) return 0;
    return kind == MK_I64 ? v->dtype == MIM_I64 : kind == MK_F64 ? v->dtype == MIM_F64 : v->dtype == MIM_BOOL;
}

/* the word keeping v (owned, which it takes over) as this kind */
static uint64_t word_take(int kind, mim_val *v) {
    uint64_t w;
    switch (kind) {
    case MK_I64: w = (uint64_t) * (const int64_t *)v->data; break;
    case MK_F64: memcpy(&w, v->data, sizeof w); break;
    case MK_BOOL: w = ((const uint8_t *)v->data)[0] != 0; break;
    default: return (uint64_t)(uintptr_t)v;
    }
    mim_release(v);
    return w;
}

/* a value as a word of this kind (for compiled code asking for one) */
static uint64_t box_word_as(int kind, mim_val *v) {
    switch (kind) {
    case MK_I64: return (uint64_t)(v && v->rank == 0 && v->dtype == MIM_I64 ? *(const int64_t *)v->data : mim_as_i64(v));
    case MK_F64: {
        double d = v && v->rank == 0 && v->dtype == MIM_F64 ? *(const double *)v->data : mim_as_f64(v);
        uint64_t w;
        memcpy(&w, &d, sizeof w);
        return w;
    }
    case MK_BOOL: return mim_as_i64(v) != 0;
    default: return (uint64_t)(uintptr_t)v;
    }
}

/* entry e's key and value in a map that keeps them as values (handles), lent */
static inline mim_val *map_key_handle(const mim_val *m, int64_t e) { return (mim_val *)(uintptr_t)MAP_KW(m, e); }
static inline mim_val *map_val_handle(const mim_val *m, int64_t e) { return (mim_val *)(uintptr_t)MAP_VW(m, e); }

static mim_val *map_key_box(const mim_val *m, int64_t e) { return word_box(MAP_KK(MAP_META(m)), MAP_KW(m, e)); }
static mim_val *map_val_box(const mim_val *m, int64_t e) { return word_box(MAP_VK(MAP_META(m)), MAP_VW(m, e)); }

/* a key's slot tag, the word its slot keeps and its hash */
static void key_tag(int kind, uint64_t kw, int64_t *tag, int64_t *w1, uint64_t *hash) {
    switch (kind) {
    case MK_I64:
        *tag = SLOT_INT;
        *w1 = (int64_t)kw;
        *hash = hash_i64((int64_t)kw);
        return;
    case MK_F64: {
        double d;
        memcpy(&d, &kw, sizeof d);
        *tag = SLOT_F64;
        *w1 = (int64_t)kw;
        *hash = hash_f64(d);
        return;
    }
    case MK_BOOL:
        *tag = 0;
        *w1 = 0;
        *hash = hash_i64((int64_t)kw);
        return;
    default: break;
    }
    const mim_val *k = (const mim_val *)(uintptr_t)kw;
    if (k && k->rank == 0 && k->dtype == MIM_I64) {
        *tag = SLOT_INT;
        *w1 = *(const int64_t *)k->data;
        *hash = hash_i64(*w1);
    } else if (k && k->rank == 0 && k->dtype == MIM_F64) {
        *tag = SLOT_F64;
        memcpy(w1, k->data, sizeof *w1);
        *hash = hash_f64(*(const double *)k->data);
    } else if (is_str(k)) {
        *tag = SLOT_STR;
        *hash = hash_str((const char *)k->data, k->len);
        *w1 = (int64_t)*hash;
    } else {
        *tag = 0;
        *w1 = 0;
        *hash = hash_val(k);
    }
}

static inline double word_f64(int64_t w) {
    double d;
    memcpy(&d, &w, sizeof d);
    return d;
}

/* entry e's key against k, the way vals_equal compares two keys */
static int entry_key_equal(const mim_val *m, int64_t e, const mim_val *k) {
    int kk = MAP_KK(MAP_META(m));
    if (kk == MK_BOXED) return vals_equal((const mim_val *)(uintptr_t)MAP_KW(m, e), k);
    mim_val *b = word_box(kk, MAP_KW(m, e));
    int eq = vals_equal(b, k);
    mim_release(b);
    return eq;
}

/* entry holding key k (its slot), or -1; *slot_out = where it is or would
 * go. A slot's byte and word decide most probes: a whole number against a
 * whole number, a float against a float, a text's hash before its bytes
 * (two keys of these kinds equal only with the same hash: their bytes
 * match); a float is never equal to a whole number or a text, nor a text
 * to anything else (as vals_equal has it); other pairs through
 * vals_equal. */
static int64_t map_find(const mim_val *m, const mim_val *k, int64_t *slot_out) {
    if (!k) hash_val(k); /* (stops the program) */
    map_meta *meta = MAP_META(m);
    int64_t kt, kw1;
    uint64_t hh;
    key_tag(MK_BOXED, (uint64_t)(uintptr_t)k, &kt, &kw1, &hh);
    uint8_t want = ctrl_of(kt, hh);
    int64_t mask = meta->nslots - 1;
    int64_t s = (int64_t)(hh & (uint64_t)mask);
    for (;;) {
        uint8_t c = meta->ctrl[s];
        if (c == 0) {
            if (slot_out) *slot_out = s;
            return -1;
        }
        int64_t st = (c >> 5) & 3;
        int eq;
        if (st != 0 && kt != 0 && c != want) eq = 0;
        else if (st == SLOT_INT) eq = kt == SLOT_INT ? (int64_t)MAP_W1(m, s) == kw1 : kt == 0 && entry_key_equal(m, s, k);
        else if (st == SLOT_F64)
            /* (a NaN key is found only by itself: the same value, as before) */
            eq = kt == SLOT_F64 && (word_f64((int64_t)MAP_W1(m, s)) == word_f64(kw1) || (MAP_KK(meta) == MK_BOXED && (const mim_val *)(uintptr_t)MAP_KW(m, s) == k));
        else if (st == SLOT_STR) {
            const mim_val *x = (const mim_val *)(uintptr_t)MAP_KW(m, s);
            eq = kt == SLOT_STR && (int64_t)MAP_W1(m, s) == kw1 && x->len == k->len && memcmp(x->data, k->data, (size_t)k->len) == 0;
        } else eq = kt != SLOT_F64 && kt != SLOT_STR && entry_key_equal(m, s, k);
        if (eq) {
            if (slot_out) *slot_out = s;
            return s;
        }
        s = (s + 1) & mask;
    }
}

/* entry e's key (of a kind its slot does not say) against the whole
 * number k, as map_find compares them (out of the probe's way: its box and
 * the thread's heap are rarely needed) */
static __attribute__((noinline, cold)) int entry_key_equal_i(const mim_val *m, int64_t e, int64_t k) {
    mim_val *bk = mim_int(k);
    int eq = entry_key_equal(m, e, bk);
    mim_release(bk);
    return eq;
}

/* the same for a whole-number key */
static int64_t map_find_i(const mim_val *m, int64_t k, int64_t *slot_out) {
    map_meta *meta = MAP_META(m);
    uint64_t hh = hash_i64(k);
    uint8_t want = ctrl_of(SLOT_INT, hh);
    const uint64_t *sl = meta->slot;
    int64_t sw = meta->sw, mask = meta->nslots - 1;
    int64_t s = (int64_t)(hh & (uint64_t)mask);
    for (;;) {
        uint8_t c = meta->ctrl[s];
        if (c == 0) {
            if (slot_out) *slot_out = s;
            return -1;
        }
        if (c == want ? (int64_t)sl[sw * s] == k : (c & (3 << 5)) == 0 && entry_key_equal_i(m, s, k)) {
            if (slot_out) *slot_out = s;
            return s;
        }
        s = (s + 1) & mask;
    }
}

/* the same for a float key (equal only to a float key: NaN to none) */
static int64_t map_find_f(const mim_val *m, double k, int64_t *slot_out) {
    map_meta *meta = MAP_META(m);
    uint64_t hh = hash_f64(k);
    uint8_t want = ctrl_of(SLOT_F64, hh);
    const uint64_t *sl = meta->slot;
    int64_t sw = meta->sw, mask = meta->nslots - 1;
    int64_t s = (int64_t)(hh & (uint64_t)mask);
    for (;;) {
        uint8_t c = meta->ctrl[s];
        if (c == 0) {
            if (slot_out) *slot_out = s;
            return -1;
        }
        if (c == want && word_f64((int64_t)sl[sw * s]) == k) {
            if (slot_out) *slot_out = s;
            return s;
        }
        s = (s + 1) & mask;
    }
}

/* the same for a text key (k a text): *hash_out its hash */
static int64_t map_find_s(const mim_val *m, const mim_val *k, int64_t *slot_out, int64_t *hash_out) {
    if (!is_str(k)) return map_find(m, k, slot_out); /* (not a text after all) */
    map_meta *meta = MAP_META(m);
    uint64_t hh = hash_str((const char *)k->data, k->len);
    if (hash_out) *hash_out = (int64_t)hh;
    uint8_t want = ctrl_of(SLOT_STR, hh);
    int64_t mask = meta->nslots - 1;
    int64_t s = (int64_t)(hh & (uint64_t)mask);
    for (;;) {
        uint8_t c = meta->ctrl[s];
        if (c == 0) {
            if (slot_out) *slot_out = s;
            return -1;
        }
        if (c == want && MAP_W1(m, s) == hh) {
            const mim_val *x = (const mim_val *)(uintptr_t)MAP_KW(m, s);
            if (x->len == k->len && memcmp(x->data, k->data, (size_t)k->len) == 0) {
                if (slot_out) *slot_out = s;
                return s;
            }
        }
        s = (s + 1) & mask;
    }
}

/* a new entry (the map has room) at an empty slot: its key's tag, the word
 * a probe compares (its key's word where sw is 2) and its hash */
static inline void map_add(mim_val *m, int64_t slot, uint64_t kw, uint64_t vw, int64_t tag, int64_t w1, uint64_t hh) {
    map_meta *meta = MAP_META(m);
    int64_t i = meta->count++;
    uint64_t *sl = meta->slot + meta->sw * slot;
    if (meta->sw == 2) {
        sl[0] = kw;
        sl[1] = vw;
    } else {
        sl[0] = (uint64_t)w1;
        sl[1] = kw;
        sl[2] = vw;
    }
    meta->ctrl[slot] = ctrl_of(tag, hh);
    ((int64_t *)(void *)m->data)[i] = slot;
}

/* a new entry whose key is not in the map (a copy or a rehash), its words
 * taken over */
static void map_add_new(mim_val *m, uint64_t kw, uint64_t vw) {
    map_meta *meta = MAP_META(m);
    int64_t tag, w1;
    uint64_t hh;
    key_tag(MAP_KK(meta), kw, &tag, &w1, &hh);
    int64_t mask = meta->nslots - 1;
    int64_t s = (int64_t)(hh & (uint64_t)mask);
    while (meta->ctrl[s]) s = (s + 1) & mask;
    map_add(m, s, kw, vw, tag, w1, hh);
}

/* insert or replace in a map that has room (takes over owned k and v, which
 * fit the map's kinds) */
static void map_put_raw(mim_val *m, mim_val *k, mim_val *v) {
    map_meta *meta = MAP_META(m);
    int64_t slot;
    int64_t e = map_find(m, k, &slot);
    if (e >= 0) {
        mim_release(k);
        if (MAP_VK(meta) == MK_BOXED) mim_release(map_val_handle(m, e));
        MAP_VW(m, e) = word_take(MAP_VK(meta), v);
        return;
    }
    int64_t tag, w1;
    uint64_t hh;
    key_tag(MK_BOXED, (uint64_t)(uintptr_t)k, &tag, &w1, &hh);
    uint64_t kw = word_take(MAP_KK(meta), k);
    map_add(m, slot, kw, word_take(MAP_VK(meta), v), tag, w1, hh);
}

/* a copy with room for `cap` entries, of the same kinds */
static mim_val *map_copy(const mim_val *m, int64_t cap) {
    map_meta *meta = MAP_META(m);
    mim_val *r = map_alloc_k(cap > meta->count ? cap : meta->count, meta->kinds);
    for (int64_t i = 0; i < meta->count; i++) {
        int64_t e = MAP_ENT(m, i);
        if (MAP_KK(meta) == MK_BOXED) mim_retain(map_key_handle(m, e));
        if (MAP_VK(meta) == MK_BOXED) mim_retain(map_val_handle(m, e));
        map_add_new(r, MAP_KW(m, e), MAP_VW(m, e));
    }
    return r;
}

/* a copy with every key and value a handle (a value of another kind is
 * going in) */
static mim_val *map_copy_boxed(const mim_val *m, int64_t cap) {
    map_meta *meta = MAP_META(m);
    mim_val *r = map_alloc(cap > meta->count ? cap : meta->count);
    for (int64_t i = 0; i < meta->count; i++)
        map_add_new(r, (uint64_t)(uintptr_t)map_key_box(m, MAP_ENT(m, i)), (uint64_t)(uintptr_t)map_val_box(m, MAP_ENT(m, i)));
    return r;
}

/* a map held once, moved into one twice as large */
static mim_val *map_grow_owned(mim_val *m) {
    map_meta *meta = MAP_META(m);
    mim_val *r = map_alloc_k(meta->cap * 2, meta->kinds);
    for (int64_t i = 0; i < meta->count; i++) map_add_new(r, MAP_KW(m, MAP_ENT(m, i)), MAP_VW(m, MAP_ENT(m, i)));
    meta->count = 0; /* (moved: nothing to release) */
    mim_release(m);
    return r;
}

/* a map being freed (free_block): the keys and values it keeps as values
 * released, its block's size put back in `len` for free_block, its index
 * freed. Here rather than in the release walk, whose path every list and
 * record takes, so that path stays as it was */
static __attribute__((noinline, cold)) void map_dealloc_meta(mim_val *m) {
    map_meta *meta = MAP_META(m);
    int kk = MAP_KK(meta), vk = MAP_VK(meta);
    for (int64_t i = 0; i < meta->count; i++) {
        if (!kk) mim_release(map_key_handle(m, MAP_ENT(m, i)));
        if (!vk) mim_release(map_val_handle(m, MAP_ENT(m, i)));
    }
    m->len = meta->cap;
    free(meta);
}

static __attribute__((noinline, cold)) void map_not(const mim_val *m, const char *fn) {
    char buf[160];
    snprintf(buf, sizeof buf, "%s: expected a map, found %s", fn, dtname(m));
    mim_panic(buf);
}

static inline mim_val *map_check(mim_val *m, const char *fn) {
    if (__builtin_expect(!m || m->dtype != MIM_MAP, 0)) map_not(m, fn);
    return m;
}

/* [k: v, …] */
mim_val *mim_map_lit(int64_t n, mim_val **keys, mim_val **vals) {
    mim_val *m = map_alloc(n);
    for (int64_t i = 0; i < n; i++) {
        mim_retain(keys[i]);
        mim_retain(vals[i]);
        map_put_raw(m, keys[i], vals[i]);
    }
    return m;
}

/* a map compiled code knows the key and value types of (kinds: MK_… of the
 * key | of the value << 8), new and empty */
mim_val *mim_map_new_k(int64_t kinds) { return map_alloc_k(4, kinds); }

/* m (made just now, held once) with its numbers kept unboxed, when every
 * key and value is of the kind given; else m as it is */
mim_val *mim_map_typed(mim_val *m, int64_t kinds) {
    map_meta *meta = MAP_META(m);
    if (meta->kinds == kinds || meta->kinds != 0 || __atomic_load_n(&m->rc, __ATOMIC_ACQUIRE) != 1) return m;
    int kk = (int)(kinds & 0xff), vk = (int)((kinds >> 8) & 0xff);
    for (int64_t i = 0; i < meta->count; i++)
        if (!word_fits(kk, map_key_handle(m, MAP_ENT(m, i))) || !word_fits(vk, map_val_handle(m, MAP_ENT(m, i)))) return m;
    if (kk == MK_BOXED) {
        for (int64_t i = 0; i < meta->count; i++) {
            int64_t e = MAP_ENT(m, i);
            MAP_VW(m, e) = word_take(vk, map_val_handle(m, e));
        }
        meta->kinds = kinds; /* (the slots stay: the same bytes and words) */
        return m;
    }
    /* (keys kept as numbers: slots of two words, a table of their own,
     * which m takes over; the old one, its words taken, freed with r) */
    mim_val *r = map_alloc_k(meta->cap, kinds);
    for (int64_t i = 0; i < meta->count; i++) {
        int64_t e = MAP_ENT(m, i);
        map_add_new(r, word_take(kk, map_key_handle(m, e)), word_take(vk, map_val_handle(m, e)));
    }
    memcpy(m->data, r->data, sizeof(int64_t) * (size_t)meta->count);
    meta->count = 0;
    const mim_desc *d = m->desc;
    m->desc = r->desc;
    r->desc = d;
    mim_release(r);
    return m;
}

/* the bits of entry e's key when it is a float NaN (kept as a number, or a
 * box), else 0 */
static uint64_t map_nan_bits(const mim_val *m, int64_t e) {
    uint64_t w = MAP_KW(m, e);
    int kk = MAP_KK(MAP_META(m));
    if (kk == MK_BOXED) {
        const mim_val *k = (const mim_val *)(uintptr_t)w;
        if (!k || k->rank != 0 || k->dtype != MIM_F64) return 0;
        memcpy(&w, k->data, sizeof w);
    } else if (kk != MK_F64) {
        return 0;
    }
    double d;
    memcpy(&d, &w, sizeof d);
    return d != d ? w : 0;
}

/* the n-th entry in order of a, a NaN key with these bits: the entry of b
 * it stands for, the one with the same bits and the same place among them
 * (a NaN key is equal only to itself: a map and its copy kept the same box
 * for it, so their keys matched; one kept as a number matches by its
 * bits), or -1 */
static int64_t map_nan_match(const mim_val *a, int64_t n, const mim_val *b, uint64_t bits) {
    int64_t rank = 0;
    for (int64_t i = 0; i < n; i++) rank += map_nan_bits(a, MAP_ENT(a, i)) == bits;
    for (int64_t i = 0; i < MAP_META(b)->count; i++)
        if (map_nan_bits(b, MAP_ENT(b, i)) == bits && rank-- == 0) return MAP_ENT(b, i);
    return -1;
}

static int map_equal(const mim_val *a, const mim_val *b) {
    if (MAP_META(a)->count != MAP_META(b)->count) return 0;
    int nan_bits = MAP_KK(MAP_META(a)) == MK_F64 || MAP_KK(MAP_META(b)) == MK_F64;
    for (int64_t i = 0; i < MAP_META(a)->count; i++) {
        int64_t e = MAP_ENT(a, i);
        uint64_t nb = nan_bits ? map_nan_bits(a, e) : 0;
        mim_val *k = map_key_box(a, e);
        int64_t f = nb ? map_nan_match(a, i, b, nb) : map_find(b, k, NULL);
        mim_release(k);
        if (f < 0) return 0;
        mim_val *x = map_val_box(a, e), *y = map_val_box(b, f);
        int eq = (int)mim_equal(x, y);
        mim_release(x);
        mim_release(y);
        if (!eq) return 0;
    }
    return 1;
}

/* Whether a float anywhere in v is NaN (lists, records, tuples, variants
 * and a map's values; not its keys, which a map matches by their bits). */
static int cplx_has_nan(const mim_val *v);
static int has_nan(const mim_val *v) {
    if (!v || v->dtype == MIM_FN) return 0;
    if (v->dtype == MIM_MAP) {
        for (int64_t i = 0; i < MAP_META(v)->count; i++) {
            mim_val *x = map_val_box(v, MAP_ENT(v, i));
            int r = has_nan(x);
            mim_release(x);
            if (r) return 1;
        }
        return 0;
    }
    if (v->dtype == MIM_OBJ && v->rank == 0) {
        mim_val **x = (mim_val **)v->data;
        for (int64_t i = 0; i < v->len; i++) {
            if (slot_raw(v, i)) {
                if ((v->desc->fbits >> i) & 1 && !MIM_SLOT_U64(v->desc, i)) {
                    double u;
                    memcpy(&u, &((const uint64_t *)v->data)[i], sizeof u);
                    if (u != u) return 1;
                }
                continue;
            }
            if (has_nan(x[i])) return 1;
        }
        return 0;
    }
    if (IS_HANDLES(v)) {
        mim_val **x = (mim_val **)v->data;
        for (int64_t i = 0; i < v->len; i++)
            if (has_nan(x[i])) return 1;
        return 0;
    }
    if (IS_CPLX(v->dtype)) return cplx_has_nan(v);
    if (IS_FLOAT(v->dtype))
        for (int64_t i = 0; i < v->len; i++) {
            double f = getf(v, i);
            if (f != f) return 1;
        }
    return 0;
}

/* a ≡ b: the same whole value all the way down, as `==` compares records
 * (numbers by value, texts and lists by length and elements, records,
 * variants and tuples by type and fields, maps by their pairs in any
 * order); a NaN is equal to nothing, itself included, as with `==` on
 * floats (mim_equal alone would call a value holding one equal to itself) */
mim_val *mim_std___deep_equal(mim_val *a, mim_val *b) { return mim_bool(!has_nan(a) && mim_equal(a, b)); }

static __attribute__((noinline, cold)) void map_missing(mim_val *k) {
    sbuf b = {0};
    sb_str(&b, "key not found: ");
    fmt_val(&b, k, 1);
    mim_panic(b.p);
}

static __attribute__((noinline)) mim_val *map_get(mim_val *m, mim_val *k) {
    int64_t e = map_find(m, k, NULL);
    if (e < 0) map_missing(k);
    return map_val_box(m, e);
}

/* m[k] = v on a `let mut` map: in place when unique, else a copy (one with
 * every word a handle when v or k does not fit the map's kinds) */
static void map_set(mim_val **slot, mim_val *k, mim_val *v) {
    mim_val *m = *slot;
    map_meta *meta = MAP_META(m);
    int fits = word_fits(MAP_KK(meta), k) && word_fits(MAP_VK(meta), v);
    int full = map_find(m, k, NULL) < 0 && meta->count == meta->cap;
    if (!fits || __atomic_load_n(&m->rc, __ATOMIC_ACQUIRE) != 1) {
        int64_t cap = full ? meta->cap * 2 : meta->cap;
        mim_val *c = fits ? map_copy(m, cap) : map_copy_boxed(m, cap);
        mim_release(m);
        *slot = m = c;
    } else if (full) {
        *slot = m = map_grow_owned(m);
    }
    mim_retain(k);
    mim_retain(v);
    map_put_raw(m, k, v);
}

/* ---- maps from compiled code with the key's type known (a whole number,
 * a float, a text) and a value as a word of the kind compiled code wants:
 * nothing boxed on the way where the map keeps them unboxed ------------- */

/* entry e's value as a word of kind vk */
static uint64_t val_word_as(const mim_val *m, int64_t e, int vk) {
    int have = MAP_VK(MAP_META(m));
    uint64_t w = MAP_VW(m, e);
    if (have == vk) return w;
    if (have == MK_BOXED) return box_word_as(vk, (mim_val *)(uintptr_t)w);
    mim_val *b = word_box(have, w);
    uint64_t r = box_word_as(vk, b);
    mim_release(b);
    return r;
}

/* entry e (found in a map held once) given the value w of kind vk: 1 when
 * done in place */
static int map_store_found(mim_val *m, int64_t e, uint64_t w, int vk) {
    int have = MAP_VK(MAP_META(m));
    if (have == vk) {
        MAP_VW(m, e) = w;
        return 1;
    }
    if (have != MK_BOXED) return 0;
    mim_val *old = map_val_handle(m, e);
    if (vk == MK_I64 && old && old->rank == 0 && old->dtype == MIM_I64 && __atomic_load_n(&old->rc, __ATOMIC_ACQUIRE) == 1) {
        *(int64_t *)old->data = (int64_t)w;
        return 1;
    }
    MAP_VW(m, e) = (uint64_t)(uintptr_t)word_box(vk, w);
    mim_release(old);
    return 1;
}

/* the generic store (boxes made for the key and the value) */
static mim_val *map_store_boxed(mim_val *m, mim_val *bk, uint64_t w, int vk) {
    mim_val *bv = word_box(vk, w), *slot = m;
    map_set(&slot, bk, bv);
    mim_release(bk);
    mim_release(bv);
    return slot;
}

int64_t mim_map_has_i(mim_val *m, int64_t k) { return map_find_i(map_check(m, "has"), k, NULL) >= 0; }
int64_t mim_map_has_f(mim_val *m, double k) { return map_find_f(map_check(m, "has"), k, NULL) >= 0; }
int64_t mim_map_has_s(mim_val *m, mim_val *k) { return map_find_s(map_check(m, "has"), k, NULL, NULL) >= 0; }

/* m[k]: the value as a word of kind vk (a missing key stops the program) */
uint64_t mim_map_get_iw(mim_val *m, int64_t k, int64_t vk) {
    int64_t e = map_find_i(map_check(m, "index"), k, NULL);
    if (e < 0) map_missing(mim_int(k));
    return val_word_as(m, e, (int)vk);
}

uint64_t mim_map_get_fw(mim_val *m, double k, int64_t vk) {
    int64_t e = map_find_f(map_check(m, "index"), k, NULL);
    if (e < 0) map_missing(mim_float(k));
    return val_word_as(m, e, (int)vk);
}

uint64_t mim_map_get_sw(mim_val *m, mim_val *k, int64_t vk) {
    int64_t e = map_find_s(map_check(m, "index"), k, NULL, NULL);
    if (e < 0) map_missing(k);
    return val_word_as(m, e, (int)vk);
}

/* `if has(m, k) { m[k] } else { d }`: one probe */
uint64_t mim_map_get_or_iw(mim_val *m, int64_t k, int64_t vk, uint64_t d) {
    int64_t e = map_find_i(map_check(m, "has"), k, NULL);
    return e < 0 ? d : val_word_as(m, e, (int)vk);
}

uint64_t mim_map_get_or_fw(mim_val *m, double k, int64_t vk, uint64_t d) {
    int64_t e = map_find_f(map_check(m, "has"), k, NULL);
    return e < 0 ? d : val_word_as(m, e, (int)vk);
}

uint64_t mim_map_get_or_sw(mim_val *m, mim_val *k, int64_t vk, uint64_t d) {
    int64_t e = map_find_s(map_check(m, "has"), k, NULL, NULL);
    return e < 0 ? d : val_word_as(m, e, (int)vk);
}

/* m[k] = w on a `let mut` map (owned, given back): in place where nothing
 * else holds the map, a new key added without a box where the map keeps
 * this key's kind and the value's unboxed */
mim_val *mim_map_set_iw(mim_val *m, int64_t k, uint64_t w, int64_t vk) {
    map_check(m, "index");
    if (__atomic_load_n(&m->rc, __ATOMIC_ACQUIRE) == 1) {
        int64_t s, e = map_find_i(m, k, &s);
        if (e >= 0) {
            if (map_store_found(m, e, w, (int)vk)) return m;
        } else if (MAP_META(m)->kinds == (MK_I64 | vk << 8)) {
            if (MAP_META(m)->count == MAP_META(m)->cap) {
                m = map_grow_owned(m);
                map_find_i(m, k, &s);
            }
            map_add(m, s, (uint64_t)k, w, SLOT_INT, k, hash_i64(k));
            return m;
        }
    }
    return map_store_boxed(m, mim_int(k), w, (int)vk);
}

mim_val *mim_map_set_fw(mim_val *m, double k, uint64_t w, int64_t vk) {
    map_check(m, "index");
    if (__atomic_load_n(&m->rc, __ATOMIC_ACQUIRE) == 1) {
        int64_t s, e = map_find_f(m, k, &s);
        if (e >= 0) {
            if (map_store_found(m, e, w, (int)vk)) return m;
        } else if (MAP_META(m)->kinds == (MK_F64 | vk << 8)) {
            if (MAP_META(m)->count == MAP_META(m)->cap) {
                m = map_grow_owned(m);
                map_find_f(m, k, &s);
            }
            uint64_t kw;
            memcpy(&kw, &k, sizeof kw);
            map_add(m, s, kw, w, SLOT_F64, (int64_t)kw, hash_f64(k));
            return m;
        }
    }
    return map_store_boxed(m, mim_float(k), w, (int)vk);
}

mim_val *mim_map_set_sw(mim_val *m, mim_val *k, uint64_t w, int64_t vk) {
    map_check(m, "index");
    if (is_str(k) && __atomic_load_n(&m->rc, __ATOMIC_ACQUIRE) == 1) {
        int64_t s, hh, e = map_find_s(m, k, &s, &hh);
        if (e >= 0) {
            if (map_store_found(m, e, w, (int)vk)) return m;
        } else if (MAP_META(m)->kinds == (MK_BOXED | vk << 8)) {
            if (MAP_META(m)->count == MAP_META(m)->cap) {
                m = map_grow_owned(m);
                map_find_s(m, k, &s, NULL);
            }
            mim_retain(k);
            map_add(m, s, (uint64_t)(uintptr_t)k, w, SLOT_STR, hh, (uint64_t)hh);
            return m;
        }
    }
    mim_retain(k);
    return map_store_boxed(m, k, w, (int)vk);
}

/* `m[k] = … m[k] …` and `m[k] = … (if has(m, k) { m[k] } else { d }) …`
 * on a `let mut` map whose values are kept as words of kind vk: the place
 * of k's value, the map made held once first (a copy where shared) and k
 * added with d where it is missing (`must`: a missing key stops the
 * program, as m[k] does); compiled code reads it, computes and stores
 * there. NULL, nothing changed: the map keeps its values another way. */
static uint64_t *map_ref_at(mim_val **slot, int64_t e) {
    mim_val *m = *slot;
    if (__atomic_load_n(&m->rc, __ATOMIC_ACQUIRE) != 1) {
        /* (the copy's entry: the same place in the order) */
        int64_t i = 0;
        while (MAP_ENT(m, i) != e) i++;
        mim_val *c = map_copy(m, MAP_META(m)->cap);
        mim_release(m);
        *slot = m = c;
        e = MAP_ENT(m, i);
    }
    return &MAP_VW(m, e);
}

/* room for one more entry in the map held once at *slot */
static mim_val *map_room(mim_val **slot) {
    mim_val *m = *slot;
    if (__atomic_load_n(&m->rc, __ATOMIC_ACQUIRE) != 1) {
        map_meta *meta = MAP_META(m);
        mim_val *c = map_copy(m, meta->count == meta->cap ? meta->cap * 2 : meta->cap);
        mim_release(m);
        *slot = m = c;
    } else if (MAP_META(m)->count == MAP_META(m)->cap) {
        *slot = m = map_grow_owned(m);
    }
    return m;
}

uint64_t *mim_map_ref_iw(mim_val **slot, int64_t k, int64_t vk, uint64_t d, int64_t must) {
    mim_val *m = map_check(*slot, "index");
    if (MAP_VK(MAP_META(m)) != vk) return NULL;
    int64_t s, e = map_find_i(m, k, &s);
    if (e >= 0) return map_ref_at(slot, e);
    if (must) map_missing(mim_int(k));
    if (MAP_KK(MAP_META(m)) != MK_I64) return NULL;
    m = map_room(slot);
    map_find_i(m, k, &s);
    map_add(m, s, (uint64_t)k, d, SLOT_INT, k, hash_i64(k));
    return &MAP_VW(m, s);
}

uint64_t *mim_map_ref_fw(mim_val **slot, double k, int64_t vk, uint64_t d, int64_t must) {
    mim_val *m = map_check(*slot, "index");
    if (MAP_VK(MAP_META(m)) != vk) return NULL;
    int64_t s, e = map_find_f(m, k, &s);
    if (e >= 0) return map_ref_at(slot, e);
    if (must) map_missing(mim_float(k));
    if (MAP_KK(MAP_META(m)) != MK_F64) return NULL;
    m = map_room(slot);
    map_find_f(m, k, &s);
    uint64_t kw;
    memcpy(&kw, &k, sizeof kw);
    map_add(m, s, kw, d, SLOT_F64, (int64_t)kw, hash_f64(k));
    return &MAP_VW(m, s);
}

uint64_t *mim_map_ref_sw(mim_val **slot, mim_val *k, int64_t vk, uint64_t d, int64_t must) {
    mim_val *m = map_check(*slot, "index");
    if (MAP_VK(MAP_META(m)) != vk || !is_str(k)) return NULL;
    int64_t s, hh, e = map_find_s(m, k, &s, &hh);
    if (e >= 0) return map_ref_at(slot, e);
    if (must) map_missing(k);
    if (MAP_KK(MAP_META(m)) != MK_BOXED) return NULL;
    m = map_room(slot);
    map_find_s(m, k, &s, NULL);
    mim_retain(k);
    map_add(m, s, (uint64_t)(uintptr_t)k, d, SLOT_STR, hh, (uint64_t)hh);
    return &MAP_VW(m, s);
}

/* (before: whole numbers only) */
int64_t mim_map_get_ii(mim_val *m, int64_t k) { return (int64_t)mim_map_get_iw(m, k, MK_I64); }
mim_val *mim_map_set_ii(mim_val *m, int64_t k, int64_t v) { return mim_map_set_iw(m, k, (uint64_t)v, MK_I64); }

mim_val *mim_std_has(mim_val *m, mim_val *k) { return mim_bool(map_find(map_check(m, "has"), k, NULL) >= 0); }

/* put(m, k, v): a new map with k set; put(xs, i, v): a new list with
 * element i replaced (the original is unchanged either way) */
mim_val *mim_std_put(mim_val *m, mim_val *k, mim_val *v) {
    if (m && m->dtype != MIM_MAP && m->rank == 1) {
        mim_val *slot = m;
        mim_retain(m); /* shared now, so the store copies */
        mim_set_index(&slot, k, v);
        return slot;
    }
    map_check(m, "put");
    map_meta *meta = MAP_META(m);
    int fits = word_fits(MAP_KK(meta), k) && word_fits(MAP_VK(meta), v);
    mim_val *r = fits ? map_copy(m, meta->count + 1) : map_copy_boxed(m, meta->count + 1);
    mim_retain(k);
    mim_retain(v);
    map_put_raw(r, k, v);
    return r;
}

/* map_of(keys, values): a map from two lists of the same length (a later
 * duplicate key wins); one pass, no copies */
mim_val *mim_std_map_of(mim_val *ks, mim_val *vs) {
    if (!ks || !vs || ks->rank != 1 || vs->rank != 1) mim_panic("map_of: expected two lists");
    if (ks->len != vs->len) {
        char buf[128];
        snprintf(buf, sizeof buf, "map_of: %lld keys but %lld values", (long long)ks->len, (long long)vs->len);
        mim_panic(buf);
    }
    mim_val *m = map_alloc(ks->len);
    for (int64_t i = 0; i < ks->len; i++) map_put_raw(m, scalar_at(ks, i), scalar_at(vs, i));
    return m;
}

/* remove(m, k): a new map without k */
mim_val *mim_std_remove(mim_val *m, mim_val *k) {
    map_check(m, "remove");
    map_meta *meta = MAP_META(m);
    mim_val *r = map_alloc_k(meta->count, meta->kinds);
    for (int64_t i = 0; i < meta->count; i++) {
        int64_t e = MAP_ENT(m, i);
        if (entry_key_equal(m, e, k)) continue;
        if (MAP_KK(meta) == MK_BOXED) mim_retain(map_key_handle(m, e));
        if (MAP_VK(meta) == MK_BOXED) mim_retain(map_val_handle(m, e));
        map_add_new(r, MAP_KW(m, e), MAP_VW(m, e));
    }
    return r;
}

static mim_val *map_column(mim_val *m, int which, const char *fn) {
    map_check(m, fn);
    int64_t n = MAP_META(m)->count;
    if (n == 0) return alloc(MIM_I64, 1, 0);
    mim_val **tmp = (mim_val **)malloc(sizeof(mim_val *) * (size_t)n);
    for (int64_t i = 0; i < n; i++) tmp[i] = which ? map_val_box(m, MAP_ENT(m, i)) : map_key_box(m, MAP_ENT(m, i));
    mim_val *r = mim_array_lit(n, tmp);
    for (int64_t e = 0; e < n; e++) mim_release(tmp[e]);
    free(tmp);
    return r;
}

mim_val *mim_std_keys(mim_val *m) { return map_column(m, 0, "keys"); }
mim_val *mim_std_values(mim_val *m) { return map_column(m, 1, "values"); }

mim_val *mim_std_map_new(void) { return map_alloc(4); }

/* ==== math (when the compiler does not know the numbers are floats) ======= */

static double math_arg(mim_val *x, const char *fn) {
    if (!x || x->rank != 0 || !(IS_NUMDT(x->dtype) && x->dtype != MIM_BOOL)) {
        char buf[96];
        snprintf(buf, sizeof buf, "math::%s: expected a number", fn);
        mim_panic(buf);
    }
    return getf(x, 0);
}

#define MATH1(name, expr) \
    mim_val *mim_std_math_##name(mim_val *a) { double x = math_arg(a, #name); return mim_float(expr); }
#define MATH2(name, expr) \
    mim_val *mim_std_math_##name(mim_val *a, mim_val *b) { double x = math_arg(a, #name), y = math_arg(b, #name); return mim_float(expr); }

/* (math::sqrt and math::exp of a complex number whose type the compiler
 * did not know: the complex ones) */
mim_val *mim_std_math_cexp(mim_val *z);
mim_val *mim_std_math_csqrt(mim_val *z);
mim_val *mim_std_math_sqrt(mim_val *a) {
    if (a && a->rank == 0 && IS_CPLX(a->dtype)) return mim_std_math_csqrt(a);
    double x = math_arg(a, "sqrt");
    return mim_float(sqrt(x));
}
MATH1(sin, sin(x))
MATH1(cos, cos(x))
MATH1(tan, tan(x))
MATH1(asin, asin(x))
MATH1(acos, acos(x))
MATH1(atan, atan(x))
MATH2(atan2, atan2(x, y))
MATH2(hypot, hypot(x, y))
mim_val *mim_std_math_exp(mim_val *a) {
    if (a && a->rank == 0 && IS_CPLX(a->dtype)) return mim_std_math_cexp(a);
    double x = math_arg(a, "exp");
    return mim_float(exp(x));
}
MATH1(ln, log(x))
MATH1(log2, log2(x))
MATH1(log10, log10(x))
MATH2(pow, pow(x, y))
MATH1(floor, floor(x))
MATH1(ceil, ceil(x))
MATH1(round, round(x))
MATH1(tanh, tanh(x))
MATH1(sinh, sinh(x))
MATH1(cosh, cosh(x))
MATH1(log1p, log1p(x))
MATH1(expm1, expm1(x))

/* math::mulmod(a, b, m): a × b modulo m for any m > 0 an i64 holds, the
 * result in 0 … m - 1 (a 128-bit product where the target has one, else
 * doubling) */
mim_val *mim_std_math_mulmod(mim_val *a, mim_val *b, mim_val *m) {
    int64_t x = mim_as_i64(a), y = mim_as_i64(b), n = mim_as_i64(m);
    if (n <= 0) mim_panic("math::mulmod: the modulus must be positive");
    x %= n;
    y %= n;
    if (x < 0) x += n;
    if (y < 0) y += n;
#if defined(__SIZEOF_INT128__)
    return mim_int((int64_t)((unsigned __int128)(uint64_t)x * (uint64_t)y % (uint64_t)n));
#else
    uint64_t r = 0, p = (uint64_t)x, q = (uint64_t)y, u = (uint64_t)n;
    while (q) {
        if (q & 1) r = r >= u - p ? r - (u - p) : r + p;
        p = p >= u - p ? p - (u - p) : p + p;
        q >>= 1;
    }
    return mim_int((int64_t)r);
#endif
}

/* math::powmod(b, e, m): b to the power e modulo m (m > 0, e ≥ 0), by
 * squaring with 128-bit products */
static uint64_t mulmod_u(uint64_t a, uint64_t b, uint64_t m) {
#if defined(__SIZEOF_INT128__)
    return (uint64_t)((unsigned __int128)a * b % m);
#else
    uint64_t r = 0;
    while (b) {
        if (b & 1) r = r >= m - a ? r - (m - a) : r + a;
        a = a >= m - a ? a - (m - a) : a + a;
        b >>= 1;
    }
    return r;
#endif
}

mim_val *mim_std_math_powmod(mim_val *b, mim_val *e, mim_val *m) {
    int64_t x = mim_as_i64(b), k = mim_as_i64(e), n = mim_as_i64(m);
    if (n <= 0 || k < 0) mim_panic("math::powmod: the modulus must be positive and the power not negative");
    x %= n;
    if (x < 0) x += n;
    uint64_t r = 1 % (uint64_t)n, p = (uint64_t)x;
    for (uint64_t q = (uint64_t)k; q; q >>= 1) {
        if (q & 1) r = mulmod_u(r, p, (uint64_t)n);
        p = mulmod_u(p, p, (uint64_t)n);
    }
    return mim_int((int64_t)r);
}

mim_val *mim_std_math_to_int(mim_val *a) {
    double x = math_arg(a, "to_int");
    if (!(x >= -9223372036854775808.0 && x < 9223372036854775808.0)) mim_panic("math::to_int: the number is NaN or too large for an i64");
    return mim_int((int64_t)x);
}


/* ==== tests (`mimic test`) ================================================= */

/* failed expectations in this run (the test is run in a process of its own) */
static int64_t g_test_failures = 0;

/* property tests run their cases quietly while they search */
static int g_expect_quiet = 0;

mim_val *mim_std_expect_quiet(mim_val *on) {
    g_expect_quiet = mim_truthy(on);
    return NULL;
}

mim_val *mim_std_expect_failures(void) { return mim_int(__atomic_load_n(&g_test_failures, __ATOMIC_RELAXED)); }

mim_val *mim_std_expect_forgive(mim_val *count) {
    __atomic_store_n(&g_test_failures, geti(count, 0), __ATOMIC_RELAXED);
    return NULL;
}

/* a property failed: its smallest case (the failure counts) */
mim_val *mim_std_prop_failed(mim_val *text, mim_val *line) {
    __atomic_fetch_add(&g_test_failures, 1, __ATOMIC_RELAXED);
    fflush(stdout);
    fprintf(stderr, "  line %lld: the property fails; the smallest failing case: %.*s\n", (long long)geti(line, 0), text ? (int)text->len : 0, text ? (const char *)text->data : "");
    return NULL;
}

static void expect_report(mim_val *text, int64_t line) {
    __atomic_fetch_add(&g_test_failures, 1, __ATOMIC_RELAXED);
    if (g_expect_quiet) return;
    fflush(stdout);
    fprintf(stderr, "  line %lld: expect(%.*s)\n", (long long)line, text ? (int)text->len : 0, text ? (const char *)text->data : "");
}

static void expect_show(const char *label, mim_val *v) {
    if (g_expect_quiet) return;
    sbuf b = {0};
    fmt_val(&b, v, 1);
    fprintf(stderr, "    %s %.*s\n", label, (int)b.n, b.p ? b.p : "");
    free(b.p);
}

/* expect(cond): the source text and line are added by the compiler */
mim_val *mim_std_expect_true(mim_val *ok, mim_val *text, mim_val *line) {
    if (!mim_truthy(ok)) expect_report(text, geti(line, 0));
    return NULL;
}

/* expect(a OP b) for a comparison: both sides are shown when it fails */
mim_val *mim_std_expect_cmp(mim_val *op, mim_val *a, mim_val *b, mim_val *text, mim_val *line) {
    int o = (int)geti(op, 0), ok;
    if (o == OP_EQ || o == OP_NE) {
        ok = (int)mim_equal(a, b) == (o == OP_EQ);
    } else {
        mim_val *r = mim_binop(o, a, b);
        ok = 1;
        for (int64_t i = 0; i < (r->rank == 0 ? 1 : r->len); i++) ok &= geti(r, i) != 0; /* every element */
        mim_release(r);
    }
    if (!ok) {
        expect_report(text, geti(line, 0));
        expect_show("left: ", a);
        expect_show("right:", b);
    }
    return NULL;
}

/* main of a test build: `--list` names the tests, `--run k` runs test k
 * (exit 1 when an expectation failed), anything else runs them all here */
int32_t mim_test_main(int32_t n, const char *const *names, mim_val *(*const *fns)(void), int32_t leak_check) {
    if (g_argc >= 2 && strcmp(g_argv[1], "--list") == 0) {
        for (int32_t i = 0; i < n; i++) printf("%s\n", names[i]);
        return mim_rt_shutdown(0);
    }
    if (g_argc >= 3 && strcmp(g_argv[1], "--run") == 0) {
        int32_t k = atoi(g_argv[2]);
        if (k < 0 || k >= n) mim_panic("no such test");
        mim_release(fns[k]());
        int32_t code = mim_rt_shutdown(leak_check);
        return g_test_failures ? 1 : code;
    }
    int32_t failed = 0;
    for (int32_t i = 0; i < n; i++) {
        int64_t before = g_test_failures;
        mim_release(fns[i]());
        int bad = g_test_failures != before;
        failed += bad;
        printf("%s %s\n", bad ? "✗" : "✓", names[i]);
    }
    printf("%d passed, %d failed\n", n - failed, failed);
    int32_t code = mim_rt_shutdown(leak_check);
    return failed ? 1 : code;
}

/* ==== characters, padding, words, slices, bases (0.2.6) =================== */

static void sb_putc(sbuf *b, char c) { sb_put(b, &c, 1); }

/* the number of characters (UTF-8 code points) in a byte range */
static int64_t utf8_count(const char *p, int64_t n) {
    int64_t k = 0;
    for (int64_t i = 0; i < n; i++)
        if (((unsigned char)p[i] & 0xC0) != 0x80) k++;
    return k;
}

/* char_code("A") → 65: the first character's code point */
mim_val *mim_std_char_code(mim_val *s) {
    const unsigned char *p = (const unsigned char *)str_arg(s, "char_code");
    int64_t n = s->len;
    if (n == 0) mim_panic("char_code: the text is empty");
    uint32_t c = p[0];
    int more = c < 0x80 ? 0 : c < 0xE0 ? 1 : c < 0xF0 ? 2 : 3;
    if (more) c &= 0x3F >> more;
    for (int i = 1; i <= more && i < n; i++) c = c << 6 | (p[i] & 0x3F);
    return mim_int((int64_t)c);
}

/* char_of(65) → "A" */
mim_val *mim_char_of_i64(int64_t c);
mim_val *mim_std_char_of(mim_val *code) { return mim_char_of_i64(int_arg(code, "char_of")); }

/* char_of with a raw number (compiled code with an i64: no boxing) */
mim_val *mim_char_of_i64(int64_t c) {
    if (c < 0 || c > 0x10FFFF || (c >= 0xD800 && c <= 0xDFFF)) {
        char buf[96];
        snprintf(buf, sizeof buf, "char_of: %lld is not a Unicode character", (long long)c);
        mim_panic(buf);
    }
    if (c < 0x80) return ascii1((unsigned char)c);
    char b[4];
    int n;
    if (c < 0x80) { b[0] = (char)c; n = 1; }
    else if (c < 0x800) { b[0] = (char)(0xC0 | c >> 6); b[1] = (char)(0x80 | (c & 0x3F)); n = 2; }
    else if (c < 0x10000) { b[0] = (char)(0xE0 | c >> 12); b[1] = (char)(0x80 | (c >> 6 & 0x3F)); b[2] = (char)(0x80 | (c & 0x3F)); n = 3; }
    else { b[0] = (char)(0xF0 | c >> 18); b[1] = (char)(0x80 | (c >> 12 & 0x3F)); b[2] = (char)(0x80 | (c >> 6 & 0x3F)); b[3] = (char)(0x80 | (c & 0x3F)); n = 4; }
    return mim_str(b, n);
}

/* text padded to `width` characters with copies of `fill` (its first character) */
static mim_val *pad_text(mim_val *s, mim_val *width, mim_val *fill, int at_start, const char *fn) {
    const char *a = str_arg(s, fn), *f = str_arg(fill, fn);
    int64_t w = int_arg(width, fn), have = utf8_count(a, s->len);
    if (fill->len == 0) mim_panic("pad: the fill text is empty");
    int64_t flen = 1;
    while (flen < fill->len && ((unsigned char)f[flen] & 0xC0) == 0x80) flen++;
    int64_t pad = w > have ? w - have : 0;
    mim_val *r = alloc(MIM_CHAR, 1, s->len + pad * flen);
    char *o = (char *)r->data;
    if (!at_start) { memcpy(o, a, (size_t)s->len); o += s->len; }
    for (int64_t i = 0; i < pad; i++) { memcpy(o, f, (size_t)flen); o += flen; }
    if (at_start) { memcpy(o, a, (size_t)s->len); o += s->len; }
    *o = 0;
    return r;
}

mim_val *mim_std_text_pad_start(mim_val *s, mim_val *width, mim_val *fill) { return pad_text(s, width, fill, 1, "pad_start"); }
mim_val *mim_std_text_pad_end(mim_val *s, mim_val *width, mim_val *fill) { return pad_text(s, width, fill, 0, "pad_end"); }

/* words("a  b\tc") → ["a" "b" "c"]: split on runs of whitespace */
/* the bytes between words: white space, and the zero byte (as strchr in a
 * string of them counted it) */
static const unsigned char word_gap[256] = {[0] = 1, [' '] = 1, ['\t'] = 1, ['\n'] = 1, ['\r'] = 1, ['\f'] = 1, ['\v'] = 1};

/* ≢ words(s): the words counted, none made */
int64_t mim_word_count(mim_val *s) {
    const unsigned char *a = (const unsigned char *)str_arg(s, "words");
    int64_t n = s->len, k = 0;
    for (int64_t i = 0; i < n; i++) k += !word_gap[a[i]] && (i == 0 || word_gap[a[i - 1]]);
    return k;
}

mim_val *mim_std_words(mim_val *s) {
    const char *a = str_arg(s, "words");
    int64_t n = s->len, k = 0, cap = 8;
    mim_val **parts = (mim_val **)malloc(sizeof(mim_val *) * (size_t)cap);
    for (int64_t i = 0; i < n;) {
        while (i < n && word_gap[(unsigned char)a[i]]) i++;
        int64_t j = i;
        while (j < n && !word_gap[(unsigned char)a[j]]) j++;
        if (j > i) {
            if (k == cap) parts = (mim_val **)realloc(parts, sizeof(mim_val *) * (size_t)(cap *= 2));
            parts[k++] = mim_str(a + i, j - i);
        }
        i = j;
    }
    mim_val *r = k == 0 ? alloc(MIM_BOXED, 1, 0) : list_take(k, parts);
    free(parts);
    return r;
}

/* the text of n bytes at a: one ASCII letter is the shared text of that
 * letter (nothing made: `slice(w, 0, 1)`, a word's first letter), any
 * other a new text */
mim_val *mim_text_of_bytes(const char *a, int64_t n) {
    if (n == 1 && (unsigned char)a[0] < 0x80) return ascii1((unsigned char)a[0]);
    return mim_str(a, n);
}

/* the letters of n bytes of the ASCII text s from byte `from` on, a list
 * of their shared texts: `cs ↑ k`, `cs ↓ k` of a chars variable that is
 * its text (codegen chars.rs), the list of the letters kept only */
mim_val *mim_std_chars(mim_val *s);
mim_val *mim_chars_range(mim_val *s, int64_t from, int64_t n) {
    mim_val *t = mim_str((const char *)s->data + from, n);
    mim_val *r = mim_std_chars(t);
    mim_release(t);
    return r;
}

/* slice(text, from, to): the bytes from..to (to excluded), as `find` and `≢`
 * count them; negative positions count from the end; a position inside a
 * multi-byte character moves to that character's edge (never half of one) */
mim_val *mim_std_slice(mim_val *s, mim_val *from, mim_val *to) {
    const char *a = str_arg(s, "slice");
    int64_t n = s->len, i = int_arg(from, "slice"), j = int_arg(to, "slice");
    if (i < 0) i += n;
    if (j < 0) j += n;
    i = i < 0 ? 0 : i > n ? n : i;
    j = j < 0 ? 0 : j > n ? n : j;
    while (i > 0 && i < n && ((unsigned char)a[i] & 0xC0) == 0x80) i--;
    while (j < n && j > 0 && ((unsigned char)a[j] & 0xC0) == 0x80) j++;
    return mim_text_of_bytes(a + i, j > i ? j - i : 0);
}

/* b[lo ‥ hi] of bytes (`__bytes_slice`, the checker writes it for a list
 * of bytes): those bytes, as bytes; none when hi <= lo; one outside the
 * list stops the program, as reading it would */
mim_val *mim_std___bytes_slice(mim_val *xs, mim_val *lo, mim_val *hi) {
    int64_t a = geti(lo, 0), b = geti(hi, 0), n = b > a ? b - a : 0, len = xs->len;
    if (n > 0 && a < 0) mim_index_fail(xs, a, NULL);
    if (n > 0 && b > len) mim_index_fail(xs, len, NULL);
    mim_val *r = alloc(MIM_U8, 1, n);
    if (n == 0) return r;
    if (xs->dtype == MIM_U8) memcpy(r->data, xs->data + a, (size_t)n);
    else
        for (int64_t j = 0; j < n; j++) ((uint8_t *)r->data)[j] = (uint8_t)geti(xs, a + j);
    return r;
}

/* `n` bytes of a list of bytes from `at` (a view of bytes made a list of its
 * own where it is read whole: the compiler checked the range), as bytes */
mim_val *mim_bytes_part(mim_val *xs, int64_t at, int64_t n) {
    if (n < 0) n = 0;
    if (n > 0 && (at < 0 || at + n > xs->len)) mim_index_fail(xs, at < 0 ? at : xs->len, NULL);
    mim_val *r = alloc(MIM_U8, 1, n);
    if (n == 0) return r;
    if (xs->dtype == MIM_U8) memcpy(r->data, xs->data + at, (size_t)n);
    else
        for (int64_t j = 0; j < n; j++) ((uint8_t *)r->data)[j] = (uint8_t)geti(xs, at + j);
    return r;
}

/* the n elements of a list of numbers from `at` made a list of their own
 * (a view of a list other than bytes read whole: mimic_ir::views), of the
 * list's own kind */
mim_val *mim_list_part(mim_val *xs, int64_t at, int64_t n) {
    if (n < 0) n = 0;
    if (n > 0 && (at < 0 || at + n > xs->len)) mim_index_fail(xs, at < 0 ? at : xs->len, NULL);
    return slice(xs, n > 0 ? at : 0, n);
}

/* an integer in base 2..36 ("ff", "-1010", "0xff" for 16): 1 and the value,
 * or 0 when the text is not one (or it overflows) */
static int int_in_base(const char *a, int64_t n, int64_t base, int64_t *out) {
    if (base < 2 || base > 36) {
        char buf[64];
        snprintf(buf, sizeof buf, "parse_int: base %lld is not between 2 and 36", (long long)base);
        mim_panic(buf);
    }
    int64_t i = 0;
    while (i < n && (a[i] == ' ' || a[i] == '\t')) i++;
    while (n > i && (a[n - 1] == ' ' || a[n - 1] == '\t' || a[n - 1] == '\n' || a[n - 1] == '\r')) n--;
    int neg = 0;
    if (i < n && (a[i] == '-' || a[i] == '+')) neg = a[i++] == '-';
    if (i + 1 < n && a[i] == '0') {
        char p = (char)(a[i + 1] | 0x20);
        if ((p == 'x' && base == 16) || (p == 'b' && base == 2) || (p == 'o' && base == 8)) i += 2;
    }
    if (i >= n) return 0;
    uint64_t v = 0, lim = neg ? (uint64_t)INT64_MAX + 1 : (uint64_t)INT64_MAX;
    for (; i < n; i++) {
        char c = a[i];
        if (c == '_') continue;
        int d = c >= '0' && c <= '9' ? c - '0' : (c | 0x20) >= 'a' && (c | 0x20) <= 'z' ? (c | 0x20) - 'a' + 10 : 99;
        if (d >= base) return 0;
        if (v > (lim - (uint64_t)d) / (uint64_t)base) return 0;
        v = v * (uint64_t)base + (uint64_t)d;
    }
    *out = neg ? (int64_t)(0 - v) : (int64_t)v;
    return 1;
}

mim_val *mim_std_is_int_base(mim_val *s, mim_val *base) {
    int64_t v;
    return mim_bool(int_in_base(str_arg(s, "parse_int"), s->len, int_arg(base, "parse_int"), &v));
}

mim_val *mim_std_to_int_base(mim_val *s, mim_val *base) {
    int64_t v = 0;
    int_in_base(str_arg(s, "parse_int"), s->len, int_arg(base, "parse_int"), &v);
    return mim_int(v);
}

/* ==== format(value, spec): `"{x:.2}"` (0.2.6) ===============================
 * spec = [[fill]align][sign][#][0][width][,|_][.precision][type]
 *   align  < left, > right, ^ centre (numbers default right, text left)
 *   sign   + always, - only negative (default), space: a space for positive
 *   #      0x, 0o, 0b before hex, octal, binary
 *   0      pad numbers with zeros after the sign
 *   ,  _   thousands separators (groups of 4 digits with _ in x, o, b)
 *   type   x X o b (integers in base 16, 8, 2), e E (exponent), f (fixed),
 *          % (percent), s (text), d (decimal) */

typedef struct {
    char fill[5];
    int fill_n;
    char align, sign, type;
    int alt, zero, group;
    int64_t width, prec;
} fspec;

/* parse a spec; 0 with a message when it is not one */
static int fspec_parse(const char *s, int64_t n, fspec *f, char *why, size_t whyn) {
    memset(f, 0, sizeof *f);
    f->fill[0] = ' ';
    f->fill_n = 1;
    f->prec = -1;
    int64_t i = 0;
    int64_t c1 = 1; /* bytes of the first character */
    while (c1 < n && ((unsigned char)s[c1] & 0xC0) == 0x80) c1++;
    if (c1 < n && strchr("<>^", s[c1])) {
        memcpy(f->fill, s, (size_t)c1);
        f->fill_n = (int)c1;
        f->align = s[c1];
        i = c1 + 1;
    } else if (i < n && strchr("<>^", s[i])) {
        f->align = s[i++];
    }
    if (i < n && strchr("+- ", s[i])) f->sign = s[i++];
    if (i < n && s[i] == '#') { f->alt = 1; i++; }
    if (i < n && s[i] == '0') { f->zero = 1; i++; }
    while (i < n && s[i] >= '0' && s[i] <= '9') f->width = f->width * 10 + (s[i++] - '0');
    if (i < n && (s[i] == ',' || s[i] == '_')) f->group = s[i++];
    if (i < n && s[i] == '.') {
        i++;
        if (i >= n || s[i] < '0' || s[i] > '9') { snprintf(why, whyn, "a precision after `.`, as in `.2`"); return 0; }
        f->prec = 0;
        while (i < n && s[i] >= '0' && s[i] <= '9') f->prec = f->prec * 10 + (s[i++] - '0');
    }
    if (i < n && strchr("xXobeEf%sd", s[i])) f->type = s[i++];
    if (i != n) { snprintf(why, whyn, "`%.*s` is not part of a format (as in `>8`, `05`, `.2`, `x`, `+,.3f`)", (int)(n - i), s + i); return 0; }
    return 1;
}

/* digits with a separator every `every` from the right */
static void group_digits(sbuf *b, const char *d, int64_t n, char sep, int every) {
    for (int64_t i = 0; i < n; i++) {
        if (i > 0 && (n - i) % every == 0) sb_putc(b, sep);
        sb_putc(b, d[i]);
    }
}

mim_val *mim_std_format(mim_val *v, mim_val *specv) {
    const char *spec = str_arg(specv, "format");
    fspec f;
    char why[160];
    if (!fspec_parse(spec, specv->len, &f, why, sizeof why)) {
        char buf[260];
        snprintf(buf, sizeof buf, "format: %s", why);
        mim_panic(buf);
    }
    sbuf body = {0};   /* the digits or text */
    const char *pre = ""; /* sign and 0x, before zero padding */
    char prebuf[8];
    int numeric = v && v->rank == 0 && IS_NUMDT(v->dtype) && v->dtype != MIM_BOOL;
    if (numeric && !IS_FLOAT(v->dtype) && !strchr("eEf%", f.type ? f.type : 'd')) {
        int64_t x = geti(v, 0);
        int neg = x < 0 && v->dtype != MIM_U64; /* (a u64 is never negative) */
        uint64_t u = neg ? (uint64_t)0 - (uint64_t)x : (uint64_t)x;
        int base = f.type == 'x' || f.type == 'X' ? 16 : f.type == 'o' ? 8 : f.type == 'b' ? 2 : 10;
        char d[72];
        int k = 0;
        do {
            int r = (int)(u % (uint64_t)base);
            d[k++] = (char)(r < 10 ? '0' + r : (f.type == 'X' ? 'A' : 'a') + r - 10);
            u /= (uint64_t)base;
        } while (u);
        for (int a = 0, z = k - 1; a < z; a++, z--) { char t = d[a]; d[a] = d[z]; d[z] = t; }
        if (f.group) group_digits(&body, d, k, f.group, base == 10 ? 3 : 4);
        else sb_put(&body, d, k);
        int p = 0;
        if (neg) prebuf[p++] = '-';
        else if (f.sign == '+' || f.sign == ' ') prebuf[p++] = f.sign;
        if (f.alt && base != 10) { prebuf[p++] = '0'; prebuf[p++] = f.type == 'X' ? 'X' : (char)f.type; }
        prebuf[p] = 0;
        pre = prebuf;
    } else if (numeric) {
        double x = IS_FLOAT(v->dtype) ? getf(v, 0) : v->dtype == MIM_U64 ? (double)(uint64_t)geti(v, 0) : (double)geti(v, 0);
        char t = f.type;
        if (t == '%') x *= 100;
        int neg = signbit(x) && !isnan(x);
        double ax = fabs(x);
        char d[400];
        if (!isfinite(ax)) snprintf(d, sizeof d, "%s", isnan(ax) ? "nan" : "inf"); /* (any C library) */
        else if (t == 'e' || t == 'E') snprintf(d, sizeof d, t == 'e' ? "%.*e" : "%.*E", (int)(f.prec < 0 ? 6 : f.prec), ax);
        else if (t == 'f' || t == '%' || f.prec >= 0) snprintf(d, sizeof d, "%.*f", (int)(f.prec < 0 ? 6 : f.prec), ax);
        else { /* as print shows it */
            sbuf tmp = {0};
            mim_val *a = mim_float(ax);
            fmt_val(&tmp, a, 0);
            mim_release(a);
            snprintf(d, sizeof d, "%.*s", (int)tmp.n, tmp.p ? tmp.p : "");
            free(tmp.p);
        }
        if (f.group && isfinite(ax)) {
            int64_t ip = 0, len = (int64_t)strlen(d);
            while (ip < len && d[ip] >= '0' && d[ip] <= '9') ip++;
            group_digits(&body, d, ip, f.group, 3);
            sb_put(&body, d + ip, len - ip);
        } else {
            sb_str(&body, d);
        }
        if (t == '%') sb_putc(&body, '%');
        int p = 0;
        if (neg) prebuf[p++] = '-';
        else if (f.sign == '+' || f.sign == ' ') prebuf[p++] = f.sign;
        prebuf[p] = 0;
        pre = prebuf;
    } else {
        fmt_val(&body, v, 0);
        if (f.prec >= 0) { /* at most `prec` characters */
            int64_t keep = 0, chars = 0;
            while (keep < (int64_t)body.n && chars <= f.prec) {
                if (((unsigned char)body.p[keep] & 0xC0) != 0x80) chars++;
                if (chars > f.prec) break;
                keep++;
            }
            body.n = (size_t)keep;
        }
    }
    int64_t len = utf8_count(pre, (int64_t)strlen(pre)) + utf8_count(body.p ? body.p : "", (int64_t)body.n);
    int64_t pad = f.width > len ? f.width - len : 0;
    sbuf out = {0};
    if (f.zero && numeric && !f.align) {
        sb_str(&out, pre);
        for (int64_t i = 0; i < pad; i++) sb_putc(&out, '0');
        sb_put(&out, body.p, (int64_t)body.n);
    } else {
        char align = f.align ? f.align : numeric ? '>' : '<';
        int64_t left = align == '>' ? pad : align == '^' ? pad / 2 : 0, right = pad - left;
        for (int64_t i = 0; i < left; i++) sb_put(&out, f.fill, f.fill_n);
        sb_str(&out, pre);
        sb_put(&out, body.p, (int64_t)body.n);
        for (int64_t i = 0; i < right; i++) sb_put(&out, f.fill, f.fill_n);
    }
    mim_val *r = mim_str(out.p ? out.p : "", (int64_t)out.n);
    free(out.p);
    free(body.p);
    return r;
}

/* ==== collections (0.2.7) ================================================== */

/* ---- sort_index: a stable merge sort, on every core for long lists ------
 * Below SORTIX_PAR keys (or on one thread) one merge sort as before. Above,
 * each thread sorts one stretch, then every round of merges is shared out
 * by output position: a part finds where it starts in each of its two runs
 * by a binary search (equal keys: the left run's first), so any number of
 * threads gives the same order, the one a stable sort gives. */
#define SORTIX_PAR 65536

/* (key, index) pairs side by side, so the merges read memory in order
 * instead of reaching each key through its index */
typedef struct { int64_t k, i; } kv_pair;

/* runs of 16 by insertion first (stable), then merges; which of a, b holds
 * the sorted pairs */
static kv_pair *kv_sort_seq(kv_pair *a, kv_pair *b, int64_t n) {
    for (int64_t lo = 0; lo < n; lo += 16) {
        int64_t hi = lo + 16 < n ? lo + 16 : n;
        for (int64_t i = lo + 1; i < hi; i++) {
            kv_pair x = a[i];
            int64_t j = i;
            while (j > lo && a[j - 1].k > x.k) {
                a[j] = a[j - 1];
                j--;
            }
            a[j] = x;
        }
    }
    for (int64_t w = 16; w < n; w *= 2) {
        for (int64_t lo = 0; lo < n; lo += 2 * w) {
            int64_t mid = lo + w < n ? lo + w : n, hi = lo + 2 * w < n ? lo + 2 * w : n;
            int64_t i = lo, j = mid, o = lo;
            while (i < mid && j < hi) b[o++] = a[j].k < a[i].k ? a[j++] : a[i++];
            while (i < mid) b[o++] = a[i++];
            while (j < hi) b[o++] = a[j++];
        }
        kv_pair *t = a;
        a = b;
        b = t;
    }
    return a;
}

/* keys boxed (texts, mixed lists): positions in idx, compared through
 * cmp_vals, `dir` 1 ascending, -1 descending; which of idx, out holds them */
static int64_t *ix_sort_seq(mim_val **k, int64_t *idx, int64_t *out, int64_t n, int dir) {
    for (int64_t w = 1; w < n; w *= 2) { /* bottom-up merge sort: stable */
        for (int64_t lo = 0; lo < n; lo += 2 * w) {
            int64_t mid = lo + w < n ? lo + w : n, hi = lo + 2 * w < n ? lo + 2 * w : n;
            int64_t i = lo, j = mid, o = lo;
            while (i < mid && j < hi) out[o++] = dir * cmp_vals(k[idx[j]], k[idx[i]]) < 0 ? idx[j++] : idx[i++];
            while (i < mid) out[o++] = idx[i++];
            while (j < hi) out[o++] = idx[j++];
        }
        int64_t *t = idx;
        idx = out;
        out = t;
    }
    return idx;
}

/* The shared rounds, for both kinds: T the element, LESS(job, x, y) whether
 * y must come before x (only when strictly less: equal keys keep their
 * order). */
typedef struct {
    void *a, *b;     /* the elements, and as many spare */
    int64_t n, run;  /* each thread's stretch */
    int64_t w;       /* this round's run length */
    int64_t grain;
    mim_val **k;     /* boxed keys */
    int dir;
} msort_job;

#define KV_LESS(J, x, y) ((x).k < (y).k)
#define IX_LESS(J, x, y) ((J)->dir * cmp_vals((J)->k[x], (J)->k[y]) < 0)

#define DEF_PAR_MSORT(NAME, T, LESS, SEQ)                                                       \
    static void NAME##_runs(void *c, int64_t lo, int64_t hi) {                                  \
        msort_job *J = (msort_job *)c;                                                          \
        T *a = (T *)J->a, *b = (T *)J->b;                                                       \
        for (int64_t s = lo; s < hi; s += J->run) {                                             \
            int64_t e = s + J->run < hi ? s + J->run : hi;                                      \
            T *r = SEQ;                                                                         \
            if (r != a + s) memcpy(a + s, r, sizeof(T) * (size_t)(e - s));                     \
        }                                                                                       \
    }                                                                                           \
    static void NAME##_merge(void *c, int64_t lo, int64_t hi) {                                 \
        msort_job *J = (msort_job *)c;                                                          \
        const T *src = (const T *)J->a;                                                         \
        T *dst = (T *)J->b;                                                                     \
        int64_t n = J->n, w = J->w;                                                             \
        for (int64_t s = lo; s < hi;) {                                                         \
            int64_t plo = s / (2 * w) * (2 * w);                                                \
            int64_t mid = plo + w < n ? plo + w : n, phi = plo + 2 * w < n ? plo + 2 * w : n;   \
            int64_t e = hi < phi ? hi : phi;                                                    \
            const T *A = src + plo, *B = src + mid;                                             \
            int64_t na = mid - plo, nb = phi - mid, p = s - plo;                                \
            /* how many of A come among the first p: A[m] does when B[p-m-1] */                 \
            /* is not less than it */                                                           \
            int64_t l = p > nb ? p - nb : 0, h = p < na ? p : na;                               \
            while (l < h) {                                                                     \
                int64_t m = l + (h - l) / 2;                                                    \
                if (!LESS(J, B[p - m - 1], A[m])) l = m + 1;                                    \
                else h = m;                                                                     \
            }                                                                                   \
            int64_t i = l, j = p - l;                                                           \
            T *o = dst + s, *oe = dst + e;                                                      \
            while (o < oe && i < na && j < nb) *o++ = LESS(J, B[j], A[i]) ? B[j++] : A[i++];    \
            while (o < oe && i < na) *o++ = A[i++];                                             \
            while (o < oe && j < nb) *o++ = B[j++];                                             \
            s = e;                                                                              \
        }                                                                                       \
    }                                                                                           \
    /* sorts J->a (J->b spare); which holds the result */                                       \
    static T *NAME##_par(msort_job *J) {                                                        \
        int64_t n = J->n, t = g_nthreads > 1 ? g_nthreads : 1;                                  \
        J->run = ((n + t - 1) / t + 15) / 16 * 16;                                              \
        parallel_for_grain(n, J->run, NAME##_runs, J);                                          \
        J->grain = n / (t * 4) > 16384 ? n / (t * 4) : 16384;                                   \
        for (J->w = J->run; J->w < n; J->w *= 2) {                                              \
            parallel_for_grain(n, J->grain, NAME##_merge, J);                                   \
            void *x = J->a;                                                                     \
            J->a = J->b;                                                                        \
            J->b = x;                                                                           \
        }                                                                                       \
        return (T *)J->a;                                                                       \
    }

DEF_PAR_MSORT(kv, kv_pair, KV_LESS, kv_sort_seq(a + s, b + s, e - s))
DEF_PAR_MSORT(ix, int64_t, IX_LESS, ix_sort_seq(J->k, a + s, b + s, e - s, J->dir))
#undef DEF_PAR_MSORT
#undef KV_LESS
#undef IX_LESS

/* on every core: enough keys, threads, and not inside a parallel loop */
static int sortix_par(int64_t n) { return n >= SORTIX_PAR && g_nthreads > 1 && !t_in_parallel; }

/* the positions of `keys` in order, stable (equal keys keep their order):
 * ascending, or descending when `desc` */
static mim_val *sort_index_dir(mim_val *keys, int desc, const char *what) {
    need(keys, what);
    if (keys->rank != 1) {
        char buf[80];
        snprintf(buf, sizeof buf, "%s: the keys must form a list", what);
        mim_panic(buf);
    }
    int64_t n = keys->len;
    int ints = (IS_INTDT(keys->dtype) && keys->dtype != MIM_U64) || keys->dtype == MIM_BOOL;
    int floats = keys->dtype == MIM_F64 || keys->dtype == MIM_F32;
    /* floats sort as integers that keep their order (negatives: every bit
     * but the sign flipped; -0 as 0, equal as compared), unless one is NaN,
     * which compares equal to everything: then boxed, as before */
    if (floats)
        for (int64_t i = 0; i < n; i++)
            if (isnan(getf(keys, i))) {
                floats = 0;
                break;
            }
    /* descending: the integers' complement, which turns their order round
     * and keeps equal keys equal */
    const int64_t flip = desc ? -1 : 0;
    if (ints || floats) {
        /* integers within a range no wider than twice their number (node
         * numbers of a graph's edges, 1.2 million in 0 … 400,000): counted,
         * then placed, in order, in two passes (stable as the merge is) */
        if (ints && n >= 64) {
            int64_t lo = geti(keys, 0) ^ flip, hi = lo;
            for (int64_t i = 1; i < n; i++) {
                int64_t k = geti(keys, i) ^ flip;
                lo = k < lo ? k : lo;
                hi = k > hi ? k : hi;
            }
            if ((uint64_t)hi - (uint64_t)lo < (uint64_t)n * 2) {
                int64_t span = hi - lo + 1;
                int64_t *at = (int64_t *)calloc((size_t)span + 1, sizeof(int64_t));
                for (int64_t i = 0; i < n; i++) at[(geti(keys, i) ^ flip) - lo + 1]++;
                for (int64_t v = 1; v <= span; v++) at[v] += at[v - 1];
                mim_val *r = alloc(MIM_I64, 1, n);
                int64_t *out = (int64_t *)r->data;
                for (int64_t i = 0; i < n; i++) out[at[(geti(keys, i) ^ flip) - lo]++] = i;
                free(at);
                return r;
            }
        }
        kv_pair *a = (kv_pair *)malloc(sizeof(kv_pair) * (size_t)(n + 1)), *b = (kv_pair *)malloc(sizeof(kv_pair) * (size_t)(n + 1));
        if (ints) {
            for (int64_t i = 0; i < n; i++) {
                a[i].k = geti(keys, i) ^ flip;
                a[i].i = i;
            }
        } else {
            for (int64_t i = 0; i < n; i++) {
                double x = getf(keys, i);
                int64_t bits;
                x = x == 0 ? 0 : x;
                memcpy(&bits, &x, 8);
                a[i].k = (bits < 0 ? bits ^ INT64_MAX : bits) ^ flip;
                a[i].i = i;
            }
        }
        kv_pair *s;
        if (sortix_par(n)) {
            msort_job J = {a, b, n, 0, 0, 0, NULL, 1};
            s = kv_par(&J);
        } else {
            s = kv_sort_seq(a, b, n);
        }
        mim_val *r = alloc(MIM_I64, 1, n);
        int64_t *out = (int64_t *)r->data;
        for (int64_t i = 0; i < n; i++) out[i] = s[i].i;
        free(a);
        free(b);
        return r;
    }
    mim_val **k = (mim_val **)malloc(sizeof(mim_val *) * (size_t)(n + 1));
    int64_t *idx = (int64_t *)malloc(sizeof(int64_t) * (size_t)(n + 1)), *out = (int64_t *)malloc(sizeof(int64_t) * (size_t)(n + 1));
    int texts = 1;
    for (int64_t i = 0; i < n; i++) {
        k[i] = scalar_at(keys, i);
        texts = texts && is_str(k[i]);
        idx[i] = i;
    }
    int64_t *s;
    if (desc && !texts) {
        /* (numbers, maybe NaN, compare unevenly: in the order this always
         * gave, sorted from the end and turned round) */
        for (int64_t i = 0; i < n; i++) idx[i] = n - 1 - i;
        s = ix_sort_seq(k, idx, out, n, 1);
        for (int64_t i = 0, j = n - 1; i < j; i++, j--) {
            int64_t t = s[i];
            s[i] = s[j];
            s[j] = t;
        }
    } else if (texts && sortix_par(n)) { /* (texts compare evenly) */
        msort_job J = {idx, out, n, 0, 0, 0, k, desc ? -1 : 1};
        s = ix_par(&J);
    } else {
        s = ix_sort_seq(k, idx, out, n, desc ? -1 : 1);
    }
    mim_val *r = alloc(MIM_I64, 1, n);
    memcpy(r->data, s, sizeof(int64_t) * (size_t)n);
    for (int64_t i = 0; i < n; i++) mim_release(k[i]);
    free(k);
    free(idx);
    free(out);
    return r;
}

/* sort_index(keys): the positions of `keys` in ascending order, stable (equal
 * keys keep their order); for sort_by, min_by, max_by, ⍋ */
mim_val *mim_std_sort_index(mim_val *keys) { return sort_index_dir(keys, 0, "sort_by"); }

/* __sort_index_down(keys): descending, equal keys in their order; for ⍒ */
mim_val *mim_std___sort_index_down(mim_val *keys) { return sort_index_dir(keys, 1, "grade_down"); }

/* group(keys, xs): a map from each key (in order of first appearance) to the
 * elements of xs with that key; for group_by */
mim_val *mim_std_group(mim_val *keys, mim_val *xs) {
    need(keys, "group_by");
    need(xs, "group_by");
    if (keys->rank != 1 || xs->rank != 1 || keys->len != xs->len) mim_panic("group_by: expected a list");
    int64_t n = keys->len, groups = 0;
    mim_val *ids = map_alloc(n);
    int64_t *gid = (int64_t *)malloc(sizeof(int64_t) * (size_t)(n + 1));
    int64_t *count = (int64_t *)calloc((size_t)(n + 1), sizeof(int64_t));
    mim_val **gkey = (mim_val **)malloc(sizeof(mim_val *) * (size_t)(n + 1));
    for (int64_t i = 0; i < n; i++) {
        mim_val *k = scalar_at(keys, i);
        int64_t e = map_find(ids, k, NULL);
        if (e < 0) {
            gkey[groups] = k;
            mim_retain(k);
            map_put_raw(ids, k, mim_int(groups));
            gid[i] = groups++;
        } else {
            gid[i] = geti(map_val_handle(ids, e), 0);
            mim_release(k);
        }
        count[gid[i]]++;
    }
    mim_val ***elems = (mim_val ***)malloc(sizeof(mim_val **) * (size_t)(groups + 1));
    int64_t *fill = (int64_t *)calloc((size_t)(groups + 1), sizeof(int64_t));
    for (int64_t g = 0; g < groups; g++) elems[g] = (mim_val **)malloc(sizeof(mim_val *) * (size_t)count[g]);
    for (int64_t i = 0; i < n; i++) elems[gid[i]][fill[gid[i]]++] = scalar_at(xs, i);
    mim_val *r = map_alloc(groups);
    for (int64_t g = 0; g < groups; g++) {
        map_put_raw(r, gkey[g], list_take(count[g], elems[g]));
        free(elems[g]);
    }
    mim_release(ids);
    free(elems);
    free(fill);
    free(gid);
    free(count);
    free(gkey);
    return r;
}

/* `keys ⌸ values ▷ +/` (⌈/ ⌊/ ×/) and `keys ⌸ 1 ▷ +/`: a map from each key
 * to its values reduced (op 0 sum, 1 maximum, 2 minimum, 3 product, 4 the
 * count), keys in order of first appearance. The lists are cut into parts
 * by their length alone; each part gets its own table, made on its own
 * core, and the tables are merged in part order at the end, so the keys'
 * order and every sum (floats too) are the same on any number of cores. */
typedef struct {
    const mim_val *keys, *vals;
    int64_t n, step, op, fl;
    int64_t *ngroups; /* per part: how many keys, and each in order */
    mim_val ***gkey;
    int64_t **iacc;
    double **facc;
} group_job;

/* keys read as whole numbers (no box) where they are */
static int group_int_keys(const mim_val *keys) {
    return !IS_HANDLES(keys) && !IS_FLOAT(keys->dtype) && keys->dtype != MIM_CHAR && keys->dtype != MIM_BOOL;
}

static inline int64_t group_i(int64_t op, int64_t x, int64_t v) {
    /* (wrapping, as i64 arithmetic does) */
    switch (op) {
    case 1: return v > x ? v : x;
    case 2: return v < x ? v : x;
    case 3: return (int64_t)((uint64_t)x * (uint64_t)v);
    default: return (int64_t)((uint64_t)x + (uint64_t)v);
    }
}

static inline double group_f(int64_t op, double x, double v) {
    switch (op) {
    case 1: return v > x ? v : x;
    case 2: return v < x ? v : x;
    case 3: return x * v;
    default: return x + v;
    }
}

/* room for `n` groups' keys and totals */
static void group_room(mim_val ***gkey, int64_t **iacc, double **facc, int64_t n) {
    *gkey = (mim_val **)realloc(*gkey, sizeof(mim_val *) * (size_t)n);
    *iacc = (int64_t *)realloc(*iacc, sizeof(int64_t) * (size_t)n);
    *facc = (double *)realloc(*facc, sizeof(double) * (size_t)n);
    if (!*gkey || !*iacc || !*facc) mim_panic("out of memory");
}

/* a part's (or the merge's) table: key → its group's number, a word */
static mim_val *group_ids(int64_t cap) { return map_alloc_k(cap < 1024 ? cap : 1024, MK_BOXED | (MK_I64 << 8)); }

/* a new key k (owned) as group g, the table grown when full */
static mim_val *group_add(mim_val *ids, mim_val *k, int64_t g) {
    if (MAP_META(ids)->count >= MAP_META(ids)->cap) ids = map_grow_owned(ids);
    map_put_raw(ids, k, mim_int(g));
    return ids;
}

static void group_part(void *ctx, int64_t lo, int64_t hi) {
    group_job *j = (group_job *)ctx;
    int ik = group_int_keys(j->keys);
    for (int64_t p = lo; p < hi; p++) {
        int64_t a = p * j->step, b = a + j->step < j->n ? a + j->step : j->n, len = b > a ? b - a : 0;
        mim_val *ids = group_ids(len);
        int64_t room = len < 1024 ? len + 1 : 1024, g = 0;
        mim_val **gkey = NULL;
        int64_t *iacc = NULL;
        double *facc = NULL;
        group_room(&gkey, &iacc, &facc, room);
        for (int64_t i = a; i < b; i++) {
            mim_val *k = NULL;
            int64_t e;
            if (ik) e = map_find_i(ids, geti(j->keys, i), NULL);
            else {
                k = scalar_at(j->keys, i);
                e = map_find(ids, k, NULL);
            }
            int64_t iv = j->op == 4 ? 1 : j->fl ? 0 : geti(j->vals, i);
            double fv = j->fl ? getf(j->vals, i) : 0;
            if (e >= 0) {
                if (k) mim_release(k);
                int64_t t = (int64_t)MAP_VW(ids, e);
                if (j->fl) facc[t] = group_f(j->op, facc[t], fv);
                else iacc[t] = group_i(j->op, iacc[t], iv);
                continue;
            }
            if (!k) k = mim_int(geti(j->keys, i));
            if (g == room) group_room(&gkey, &iacc, &facc, room *= 2);
            mim_retain(k); /* (one for the table, one for gkey) */
            ids = group_add(ids, k, g);
            gkey[g] = k;
            facc[g] = fv;
            iacc[g] = iv;
            g++;
        }
        mim_release(ids);
        j->ngroups[p] = g;
        j->gkey[p] = gkey;
        j->iacc[p] = iacc;
        j->facc[p] = facc;
    }
}

mim_val *mim_std_group_reduce(mim_val *keys, mim_val *vals, mim_val *opv) {
    int64_t op = geti(opv, 0);
    need(keys, "group");
    if (op != 4) need(vals, "group");
    if (keys->rank != 1 || (op != 4 && (vals->rank != 1 || vals->len != keys->len)))
        mim_panic("⌸ with a reduction: the keys and the values must be lists of the same length");
    if (op != 4 && (IS_HANDLES(vals) || vals->dtype == MIM_CHAR)) mim_panic("⌸ with a reduction: the values must be numbers");
    int fl = op != 4 && IS_FLOAT(vals->dtype);
    int64_t n = keys->len, parts = n / 16384;
    if (parts > 64) parts = 64;
    if (parts < 1) parts = 1;
    group_job j = {keys, vals, n, (n + parts - 1) / parts, op, fl, NULL, NULL, NULL, NULL};
    if (j.step < 1) j.step = 1;
    j.ngroups = (int64_t *)calloc((size_t)parts, sizeof(int64_t));
    j.gkey = (mim_val ***)calloc((size_t)parts, sizeof(mim_val **));
    j.iacc = (int64_t **)calloc((size_t)parts, sizeof(int64_t *));
    j.facc = (double **)calloc((size_t)parts, sizeof(double *));
    if (!j.ngroups || !j.gkey || !j.iacc || !j.facc) mim_panic("out of memory");
    parallel_for_grain(parts, 1, group_part, &j);
    /* merged in part order: a key's first part decides its place */
    int64_t total = 0;
    for (int64_t p = 0; p < parts; p++) total += j.ngroups[p];
    mim_val *ids = group_ids(total);
    mim_val **gkey = (mim_val **)malloc(sizeof(mim_val *) * (size_t)(total + 1));
    int64_t *iacc = (int64_t *)malloc(sizeof(int64_t) * (size_t)(total + 1));
    double *facc = (double *)malloc(sizeof(double) * (size_t)(total + 1));
    if (!gkey || !iacc || !facc) mim_panic("out of memory");
    int64_t g = 0;
    for (int64_t p = 0; p < parts; p++) {
        for (int64_t t = 0; t < j.ngroups[p]; t++) {
            mim_val *k = j.gkey[p][t];
            int64_t e = map_find(ids, k, NULL);
            if (e >= 0) {
                mim_release(k);
                int64_t u = (int64_t)MAP_VW(ids, e);
                if (fl) facc[u] = group_f(op, facc[u], j.facc[p][t]);
                else iacc[u] = group_i(op, iacc[u], j.iacc[p][t]);
                continue;
            }
            mim_retain(k); /* (the part's reference goes to gkey) */
            ids = group_add(ids, k, g);
            gkey[g] = k;
            facc[g] = j.facc[p][t];
            iacc[g] = j.iacc[p][t];
            g++;
        }
        free(j.gkey[p]);
        free(j.iacc[p]);
        free(j.facc[p]);
    }
    mim_release(ids);
    mim_val *r = map_alloc(g);
    for (int64_t t = 0; t < g; t++) map_put_raw(r, gkey[t], fl ? (vals->dtype == MIM_F32 ? mim_float32(facc[t]) : mim_float(facc[t])) : mim_int(iacc[t]));
    free(gkey);
    free(iacc);
    free(facc);
    free(j.ngroups);
    free(j.gkey);
    free(j.iacc);
    free(j.facc);
    return r;
}

/* contract_failed(message): a broken `requires` or `ensures` (status 101) */
mim_val *mim_std_contract_failed(mim_val *message) {
    fflush(stdout);
    char buf[1200];
    snprintf(buf, sizeof buf, "contract broken: %s", str_arg(message, "contract_failed"));
    mim_panic(buf);
    return NULL;
}

/* panic(message): stop the program with a message (status 101) */
mim_val *mim_std_panic(mim_val *message) {
    fflush(stdout);
    mim_panic(str_arg(message, "panic"));
    return NULL;
}

/* ==== math::fft and math::ifft (0.4.6) =====================================
 * The discrete Fourier transform of a list of numbers (complex, or real
 * taken as complex), any length: a power of two by an iterative radix-2
 * transform (the first stages block by block in cache, the rest across the
 * whole list; both in parallel for large lists), any other length by
 * Bluestein's chirp z-transform through power-of-two ones, all in f64:
 * the result is a list of c128. ifft divides by the length. */

/* e^(iπk/h) for each half-width h = 1, 2, 4, … and k < h, stage after
 * stage (w[h - 1 + k]): one table serves every smaller size as its prefix.
 * The largest made so far is kept; a larger one replaces it (the old one
 * is not freed, as another thread may still read it: at most twice the
 * largest table in all). The size is stored with the numbers, so one
 * pointer read gives both. */
#define FFT_PI 3.14159265358979323846
typedef struct { int64_t n; double w[]; } fft_table;
static fft_table *g_fft_tw;

static const double *fft_twiddles(int64_t n) {
    fft_table *t = __atomic_load_n(&g_fft_tw, __ATOMIC_ACQUIRE);
    if (t && t->n >= n) return t->w;
    t = (fft_table *)malloc(sizeof(fft_table) + sizeof(double) * 2 * (size_t)n);
    if (!t) mim_panic("out of memory");
    t->n = n;
    /* the widest stage computed, each narrower one read from it: the angle
     * πk/h is π(ks)/(hs) for s a power of two, the same quotient exactly */
    int64_t top = 1;
    while (top * 2 < n) top *= 2;
    double *w = t->w + 2 * (top - 1);
    for (int64_t k = 0; k < top; k++) {
        /* (a quarter turn exactly i: small transforms of whole numbers
         * come out whole) */
        double a = FFT_PI * (double)k / (double)top;
        w[2 * k] = 2 * k == top ? 0.0 : cos(a);
        w[2 * k + 1] = 2 * k == top ? 1.0 : sin(a);
    }
    for (int64_t h = 1; h < top; h *= 2)
        for (int64_t k = 0, s = top / h; k < h; k++) {
            t->w[2 * (h - 1 + k)] = w[2 * k * s];
            t->w[2 * (h - 1 + k) + 1] = w[2 * k * s + 1];
        }
    __atomic_store_n(&g_fft_tw, t, __ATOMIC_RELEASE);
    return t->w;
}

/* the stages of half-width lo … hi - 1 (powers of two) over z[0 … m),
 * complex numbers as pairs; sign -1 forwards, 1 backwards */
static void fft_stages(double *z, int64_t m, int64_t lo, int64_t hi, const double *tw, double sign) {
    for (int64_t h = lo; h < hi; h *= 2) {
        if (h == 1) {
            for (int64_t s = 0; s < m; s += 2) {
                double *a = z + 2 * s, *b = a + 2;
                double ar = a[0], ai = a[1], br = b[0], bi = b[1];
                a[0] = ar + br; a[1] = ai + bi;
                b[0] = ar - br; b[1] = ai - bi;
            }
            continue;
        }
        const double *w = tw + 2 * (h - 1);
        for (int64_t s = 0; s < m; s += 2 * h) {
            double *a = z + 2 * s, *b = a + 2 * h;
            for (int64_t k = 0; k < h; k++) {
                double wr = w[2 * k], wi = sign * w[2 * k + 1];
                double br = b[2 * k], bi = b[2 * k + 1];
                double xr = wr * br - wi * bi, xi = wr * bi + wi * br;
                double ar = a[2 * k], ai = a[2 * k + 1];
                b[2 * k] = ar - xr; b[2 * k + 1] = ai - xi;
                a[2 * k] = ar + xr; a[2 * k + 1] = ai + xi;
            }
        }
    }
}

/* 2048 points (32 KiB) to a block: its first stages stay in the L1 cache */
#define FFT_BLOCK 2048

typedef struct { double *z; int64_t block, h; const double *tw; double sign; } fft_job;

/* blocks lo … hi - 1, each through the stages that stay within a block */
static void fft_blocks(void *ctx, int64_t lo, int64_t hi) {
    fft_job *j = (fft_job *)ctx;
    for (int64_t b = lo; b < hi; b++) fft_stages(j->z + 2 * b * j->block, j->block, 1, j->block, j->tw, j->sign);
}

/* butterflies lo … hi - 1 of the stage of half-width j->h (h ≥ FFT_BLOCK,
 * so a chunk of them lies within one group) */
static void fft_wide(void *ctx, int64_t lo, int64_t hi) {
    fft_job *j = (fft_job *)ctx;
    int64_t h = j->h;
    const double *w = j->tw + 2 * (h - 1);
    double sign = j->sign;
    while (lo < hi) {
        int64_t g = lo / h, k = lo % h, end = (g + 1) * h < hi ? (g + 1) * h : hi;
        double *a = j->z + 2 * (2 * g * h), *b = a + 2 * h;
        for (; lo < end; lo++, k++) {
            double wr = w[2 * k], wi = sign * w[2 * k + 1];
            double br = b[2 * k], bi = b[2 * k + 1];
            double xr = wr * br - wi * bi, xi = wr * bi + wi * br;
            double ar = a[2 * k], ai = a[2 * k + 1];
            b[2 * k] = ar - xr; b[2 * k + 1] = ai - xi;
            a[2 * k] = ar + xr; a[2 * k + 1] = ai + xi;
        }
    }
}

/* z (n a power of two, its points already in bit-reversed order)
 * transformed in place */
static void fft_pow2_ordered(double *z, int64_t n, double sign) {
    if (n < 2) return;
    const double *tw = fft_twiddles(n);
    int64_t block = n < FFT_BLOCK ? n : FFT_BLOCK;
    fft_job j = {z, block, 0, tw, sign};
    /* (parallel from 2^16 points: a block is about 30k operations) */
    parallel_for_grain(n / block, n >= 65536 ? 1 : n / block, fft_blocks, &j);
    for (int64_t h = block; h < n; h *= 2) {
        j.h = h;
        parallel_for_grain(n / 2, n >= 65536 ? 8192 : n / 2, fft_wide, &j);
    }
}

/* r + 1 in the reversed bits of n's (a power of two) */
static inline int64_t fft_next_rev(int64_t r, int64_t n) {
    int64_t bit = n >> 1;
    while (bit && (r & bit)) { r ^= bit; bit >>= 1; }
    return r | bit;
}

/* out[rev(i)] = x[i] for n a power of two: the bit-reversed order */
static void fft_scatter(double *out, const double *x, int64_t n) {
    for (int64_t i = 0, r = 0; i < n; i++) {
        out[2 * r] = x[2 * i];
        out[2 * r + 1] = x[2 * i + 1];
        r = fft_next_rev(r, n);
    }
}

/* the transform of x (n pairs) into out (n pairs; not x): sign -1 forwards */
static void fft_any(double *out, const double *x, int64_t n, double sign) {
    if (n == 0) return;
    if ((n & (n - 1)) == 0) {
        fft_scatter(out, x, n);
        fft_pow2_ordered(out, n, sign);
        return;
    }
    /* Bluestein: X_k = c_k Σ (x_t c_t) conj(c_(k-t)), with c_t = e^(sign iπt²/n),
     * the sum a convolution of length m ≥ 2n - 1 (a power of two) */
    int64_t m = 1;
    while (m < 2 * n - 1) m *= 2;
    double *c = (double *)malloc(sizeof(double) * 2 * (size_t)n);
    double *a = (double *)calloc(2 * (size_t)m, sizeof(double));
    double *b = (double *)calloc(2 * (size_t)m, sizeof(double));
    double *t = (double *)malloc(sizeof(double) * 2 * (size_t)m);
    if (!c || !a || !b || !t) mim_panic("out of memory");
    /* k² mod 2n (stepped: (k + 1)² = k² + 2k + 1) keeps the angle small,
     * so accurate for any n */
    for (int64_t k = 0, q = 0; k < n; q = (q + 2 * k + 1) % (2 * n), k++) {
        double ang = sign * FFT_PI * (double)q / (double)n;
        c[2 * k] = cos(ang);
        c[2 * k + 1] = sin(ang);
    }
    for (int64_t k = 0; k < n; k++) {
        double xr = x[2 * k], xi = x[2 * k + 1], cr = c[2 * k], ci = c[2 * k + 1];
        a[2 * k] = xr * cr - xi * ci;
        a[2 * k + 1] = xr * ci + xi * cr;
        b[2 * k] = cr;
        b[2 * k + 1] = -ci;
        if (k > 0) {
            b[2 * (m - k)] = cr;
            b[2 * (m - k) + 1] = -ci;
        }
    }
    fft_scatter(t, a, m);
    fft_pow2_ordered(t, m, -1.0);
    fft_scatter(a, b, m);
    fft_pow2_ordered(a, m, -1.0);
    for (int64_t k = 0; k < m; k++) {
        double pr = t[2 * k], pi = t[2 * k + 1], qr = a[2 * k], qi = a[2 * k + 1];
        b[2 * k] = pr * qr - pi * qi;
        b[2 * k + 1] = pr * qi + pi * qr;
    }
    fft_scatter(t, b, m);
    fft_pow2_ordered(t, m, 1.0);
    double inv = 1.0 / (double)m;
    for (int64_t k = 0; k < n; k++) {
        double pr = t[2 * k] * inv, pi = t[2 * k + 1] * inv, cr = c[2 * k], ci = c[2 * k + 1];
        out[2 * k] = pr * cr - pi * ci;
        out[2 * k + 1] = pr * ci + pi * cr;
    }
    free(c);
    free(a);
    free(b);
    free(t);
}

static mim_val *fft_of(mim_val *xs, double sign, const char *fn) {
    if (!xs || xs->rank != 1 || !(IS_CPLX(xs->dtype) || (IS_NUMDT(xs->dtype) && xs->dtype != MIM_BOOL))) {
        char buf[160];
        snprintf(buf, sizeof buf, "math::%s: expected a list of numbers, found %s", fn, dtname(xs));
        mim_panic(buf);
    }
    int64_t n = xs->len;
    mim_val *r = alloc(MIM_C128, 1, n);
    if (n == 0) return r;
    double *out = (double *)r->data;
    if ((n & (n - 1)) == 0) {
        /* a power of two: the input read straight into bit-reversed order */
        if (xs->dtype == MIM_C128) fft_scatter(out, (const double *)xs->data, n);
        else if (xs->dtype == MIM_F64) {
            const double *x = (const double *)xs->data;
            for (int64_t i = 0, q = 0; i < n; i++, q = fft_next_rev(q, n)) {
                out[2 * q] = x[i];
                out[2 * q + 1] = 0.0;
            }
        } else
            for (int64_t i = 0, q = 0; i < n; i++, q = fft_next_rev(q, n)) getc2(xs, i, &out[2 * q], &out[2 * q + 1]);
        fft_pow2_ordered(out, n, sign);
    } else {
        /* the input as pairs of f64: borrowed when it is c128 already */
        const double *x = xs->dtype == MIM_C128 ? (const double *)xs->data : NULL;
        double *own = NULL;
        if (!x) {
            own = (double *)malloc(sizeof(double) * 2 * (size_t)n);
            if (!own) mim_panic("out of memory");
            for (int64_t i = 0; i < n; i++) getc2(xs, i, &own[2 * i], &own[2 * i + 1]);
            x = own;
        }
        fft_any(out, x, n, sign);
        free(own);
    }
    if (sign > 0) {
        double scale = 1.0 / (double)n;
        for (int64_t i = 0; i < 2 * n; i++) out[i] *= scale;
    }
    return r;
}

mim_val *mim_std_math_fft(mim_val *xs) { return fft_of(xs, -1.0, "fft"); }
mim_val *mim_std_math_ifft(mim_val *xs) { return fft_of(xs, 1.0, "ifft"); }

/* ==== linalg (0.4.6) ========================================================
 * LU with partial pivoting, QR by Householder reflections, Cholesky, the
 * determinant, the inverse and solving, on real matrices: a list of rows
 * (`[[f64]]`, or of whole numbers) or a matrix made by `⥊`. A result is a
 * matrix of the same kind as the argument. Each works on its own row-major
 * copy; the rows of a large trailing update are shared out over the cores. */

static void la_fail(const char *fn, const char *what) {
    char buf[240];
    snprintf(buf, sizeof buf, "%s: %s", fn, what);
    mim_panic(buf);
}

static int la_real(const mim_val *v) { return v && IS_NUMDT(v->dtype); }

/* a matrix's worth of f64 scratch: the runtime's block for its size, on
 * 2 MB pages on Linux once it is megabytes (its first touch faults once a
 * 2 MB page, not once a 4 KB one: the copies of a 1,000 × 1,000 matrix
 * spent as long in the kernel as LU took) */
static double *la_alloc(int64_t count) {
    size_t n = sizeof(double) * (size_t)(count > 0 ? count : 1);
    double *p = (double *)big_malloc(n);
    if (!p) mim_panic("out of memory");
    mim_big_pages(p, n);
    return p;
}

static double *la_zeros(int64_t count) {
    double *p = la_alloc(count);
    memset(p, 0, sizeof(double) * (size_t)(count > 0 ? count : 1));
    return p;
}

#define la_release big_free


/* a matrix argument as a fresh row-major buffer of r × c f64; *as_rows: it
 * was a list of rows */
static double *la_matrix(const mim_val *a, int64_t *r, int64_t *c, int *as_rows, const char *fn) {
    if (a && (IS_CPLX(a->dtype) || (a->dtype == MIM_BOXED && a->len > 0 && IS_CPLX(((mim_val *const *)a->data)[0]->dtype))))
        la_fail(fn, "works on real matrices (f64), not complex ones");
    if (a && a->rank == 2 && la_real(a)) {
        *r = dim_of(a, 0);
        *c = dim_of(a, 1);
        *as_rows = 0;
        double *d = la_alloc(a->len);
        for (int64_t i = 0; i < a->len; i++) d[i] = getf(a, i);
        return d;
    }
    if (a && a->rank == 1 && (a->dtype == MIM_BOXED || a->len == 0)) {
        int64_t n = a->len, k = 0;
        mim_val *const *rows = (mim_val *const *)a->data;
        for (int64_t i = 0; i < n; i++) {
            const mim_val *row = rows[i];
            if (!row || row->rank != 1 || !la_real(row)) la_fail(fn, "expected a matrix: a list of rows of numbers, or one made by ⥊");
            if (i == 0) k = row->len;
            else if (row->len != k) {
                char buf[160];
                snprintf(buf, sizeof buf, "the rows differ in length (%lld and %lld)", (long long)k, (long long)row->len);
                la_fail(fn, buf);
            }
        }
        *r = n;
        *c = k;
        *as_rows = 1;
        double *d = la_alloc(n * k);
        for (int64_t i = 0; i < n; i++) {
            const mim_val *row = rows[i];
            if (row->dtype == MIM_F64) memcpy(d + i * k, row->data, sizeof(double) * (size_t)k);
            else
                for (int64_t j = 0; j < k; j++) d[i * k + j] = getf(row, j);
        }
        return d;
    }
    la_fail(fn, "expected a matrix: a list of rows of numbers, or one made by ⥊");
    return NULL;
}

static double *la_square(const mim_val *a, int64_t *n, int *as_rows, const char *fn) {
    int64_t r, c;
    double *d = la_matrix(a, &r, &c, as_rows, fn);
    if (r != c) {
        char buf[160];
        snprintf(buf, sizeof buf, "needs a square matrix, not %lld × %lld", (long long)r, (long long)c);
        la_release(d);
        la_fail(fn, buf);
    }
    *n = r;
    return d;
}

/* an r × c result of the kind asked for, to be filled row by row (la_row) */
static mim_val *la_new_out(int64_t r, int64_t c, int as_rows) {
    if (!as_rows) {
        int64_t dims[2] = {r, c};
        return alloc_shaped(MIM_F64, 2, dims);
    }
    mim_val *v = alloc(MIM_BOXED, 1, r);
    for (int64_t i = 0; i < r; i++) ((mim_val **)v->data)[i] = alloc(MIM_F64, 1, c);
    return v;
}

static double *la_row(mim_val *m, int64_t i, int64_t c) {
    if (m->rank == 1 && m->dtype == MIM_BOXED) return (double *)((mim_val **)m->data)[i]->data;
    return (double *)m->data + i * c;
}

/* r × c numbers as a matrix of the kind asked for */
static mim_val *la_out(const double *d, int64_t r, int64_t c, int as_rows) {
    if (!as_rows) {
        int64_t dims[2] = {r, c};
        mim_val *m = alloc_shaped(MIM_F64, 2, dims);
        if (r * c) memcpy(m->data, d, sizeof(double) * (size_t)(r * c));
        return m;
    }
    mim_val *v = alloc(MIM_BOXED, 1, r);
    for (int64_t i = 0; i < r; i++) {
        mim_val *row = alloc(MIM_F64, 1, c);
        if (c) memcpy(row->data, d + i * c, sizeof(double) * (size_t)c);
        ((mim_val **)v->data)[i] = row;
    }
    return v;
}

static mim_val *la_vec(const double *d, int64_t n) {
    mim_val *v = alloc(MIM_F64, 1, n);
    if (n) memcpy(v->data, d, sizeof(double) * (size_t)n);
    return v;
}

/* LU by blocks of LU_NB columns (right-looking, as LAPACK's getrf): a
 * panel of LU_NB columns is factored with partial pivoting, whole rows
 * exchanged; the panel's rows to its right are solved with its unit lower
 * triangle (U12); then the trailing matrix takes all LU_NB rank-one updates
 * in one pass (A22 -= L21 U12), each row read and written once a block
 * instead of once a column: an n × n matrix that does not fit the cache is
 * streamed n / LU_NB times, not n. */
#define LU_NB 8

typedef struct { double *a; int64_t n, k, nb; } lu_job;

/* rows lo … hi - 1 (counted from k + nb) of the trailing matrix, less
 * L21 U12 */
static void lu_trail(void *ctx, int64_t lo, int64_t hi) {
    lu_job *j = (lu_job *)ctx;
    int64_t n = j->n, k = j->k, nb = j->nb, c0 = k + nb, w = n - c0;
    double *a = j->a;
    const double *u[LU_NB];
    for (int64_t t = 0; t < nb; t++) u[t] = a + (k + t) * n + c0;
    for (int64_t i = c0 + lo; i < c0 + hi; i++) {
        double *row = a + i * n;
        double l[LU_NB];
        for (int64_t t = 0; t < nb; t++) l[t] = row[k + t];
        double *dst = row + c0;
        if (nb == LU_NB) {
            for (int64_t c = 0; c < w; c++) {
                double s = dst[c];
                s -= l[0] * u[0][c];
                s -= l[1] * u[1][c];
                s -= l[2] * u[2][c];
                s -= l[3] * u[3][c];
                s -= l[4] * u[4][c];
                s -= l[5] * u[5][c];
                s -= l[6] * u[6][c];
                s -= l[7] * u[7][c];
                dst[c] = s;
            }
        } else {
            for (int64_t t = 0; t < nb; t++) {
                double lt = l[t];
                const double *ut = u[t];
                if (lt != 0.0)
                    for (int64_t c = 0; c < w; c++) dst[c] -= lt * ut[c];
            }
        }
    }
}

/* a (n × n, row-major) in place as L below the diagonal (its ones not
 * stored) and U on and above it, rows exchanged as partial pivoting asks:
 * row i of the result is row perm[i] of a. Returns the sign of the
 * permutation, or 0 when a column has no pivot (U singular: that column
 * is passed over, as LAPACK does) */
static int lu_factor(double *a, int64_t n, int64_t *perm) {
    int sign = 1, singular = 0;
    for (int64_t i = 0; i < n; i++) perm[i] = i;
    for (int64_t k = 0; k < n; k += LU_NB) {
        int64_t nb = n - k < LU_NB ? n - k : LU_NB, end = k + nb;
        /* the panel: columns k … end - 1, all rows from k down */
        for (int64_t c = k; c < end; c++) {
            int64_t p = c;
            double best = fabs(a[c * n + c]);
            for (int64_t i = c + 1; i < n; i++) {
                double v = fabs(a[i * n + c]);
                if (v > best) { best = v; p = i; }
            }
            if (best == 0.0) {
                singular = 1;
                continue;
            }
            if (p != c) {
                double *x = a + c * n, *y = a + p * n;
                for (int64_t q = 0; q < n; q++) {
                    double t = x[q];
                    x[q] = y[q];
                    y[q] = t;
                }
                int64_t t = perm[c];
                perm[c] = perm[p];
                perm[p] = t;
                sign = -sign;
            }
            const double *pc = a + c * n;
            double piv = pc[c];
            for (int64_t i = c + 1; i < n; i++) {
                double *pi = a + i * n;
                double l = pi[c] / piv;
                pi[c] = l;
                if (l != 0.0)
                    for (int64_t q = c + 1; q < end; q++) pi[q] -= l * pc[q];
            }
        }
        if (end >= n) break;
        /* U12: the panel's rows right of it, solved with its unit lower
         * triangle */
        for (int64_t r = k + 1; r < end; r++) {
            double *dst = a + r * n;
            for (int64_t t = k; t < r; t++) {
                double l = dst[t];
                const double *src = a + t * n;
                if (l != 0.0)
                    for (int64_t q = end; q < n; q++) dst[q] -= l * src[q];
            }
        }
        /* A22 -= L21 U12, rows shared out (in parallel once about 64k
         * multiply-adds a task) */
        lu_job j = {a, n, k, nb};
        int64_t rest = n - end, per = (n - end) * nb;
        int64_t grain = rest * per >= 65536 ? (65536 + per - 1) / (per > 0 ? per : 1) : rest;
        parallel_for_grain(rest, grain < 1 ? 1 : grain, lu_trail, &j);
    }
    return singular ? 0 : sign;
}

/* x (n numbers, the right-hand side in perm's order already) solved in
 * place with LU's factors */
static void lu_subst(const double *lu, int64_t n, double *x, int64_t stride) {
    for (int64_t i = 0; i < n; i++) {
        double s = x[i * stride];
        const double *row = lu + i * n;
        for (int64_t c = 0; c < i; c++) s -= row[c] * x[c * stride];
        x[i * stride] = s;
    }
    for (int64_t i = n - 1; i >= 0; i--) {
        double s = x[i * stride];
        const double *row = lu + i * n;
        for (int64_t c = i + 1; c < n; c++) s -= row[c] * x[c * stride];
        x[i * stride] = s / row[i];
    }
}

/* the largest |number| of a matrix, and whether LU's pivots are too small
 * next to it to trust a solution (as ⌹ decides) */
static double la_big(const double *a, int64_t len) {
    double big = 0.0;
    for (int64_t i = 0; i < len; i++) big = fabs(a[i]) > big ? fabs(a[i]) : big;
    return big;
}

static int lu_regular(const double *lu, int64_t n, double big) {
    double tiny = big * 1e-12;
    for (int64_t i = 0; i < n; i++)
        if (!(fabs(lu[i * n + i]) > tiny)) return 0;
    return 1;
}

/* linalg::lu(a): [L, U, p] with L·U = the rows p[0], p[1], … of a */
mim_val *mim_std_linalg___lu(mim_val *m) {
    int64_t n;
    int as_rows;
    double *a = la_square(m, &n, &as_rows, "linalg::lu");
    int64_t *perm = (int64_t *)malloc(sizeof(int64_t) * (size_t)(n ? n : 1));
    if (!perm) mim_panic("out of memory");
    lu_factor(a, n, perm);
    /* L and U written straight into the results, row by row */
    mim_val *lm = la_new_out(n, n, as_rows), *um = la_new_out(n, n, as_rows);
    for (int64_t i = 0; i < n; i++) {
        const double *src = a + i * n;
        double *l = la_row(lm, i, n), *u = la_row(um, i, n);
        memcpy(l, src, sizeof(double) * (size_t)i);
        l[i] = 1.0;
        memset(l + i + 1, 0, sizeof(double) * (size_t)(n - i - 1));
        memset(u, 0, sizeof(double) * (size_t)i);
        memcpy(u + i, src + i, sizeof(double) * (size_t)(n - i));
    }
    mim_val *p = alloc(MIM_I64, 1, n);
    if (n) memcpy(p->data, perm, sizeof(int64_t) * (size_t)n);
    mim_val *parts[3] = {lm, um, p};
    la_release(a);
    free(perm);
    return list_take(3, parts);
}

/* parts[i] (linalg's lu and qr, made as one list of their matrices) */
mim_val *mim_std_linalg___part(mim_val *parts, mim_val *i, mim_val *like) {
    (void)like;
    int64_t k = int_arg(i, "linalg");
    if (!parts || parts->rank != 1 || !IS_HANDLES(parts) || k < 0 || k >= parts->len) mim_panic("linalg: a factorization's part out of range");
    mim_val *r = ((mim_val **)parts->data)[k];
    mim_retain(r);
    return r;
}

/* linalg::det(a) */
mim_val *mim_std_linalg_det(mim_val *m) {
    int64_t n;
    int as_rows;
    double *a = la_square(m, &n, &as_rows, "linalg::det");
    int64_t *perm = (int64_t *)malloc(sizeof(int64_t) * (size_t)(n ? n : 1));
    if (!perm) mim_panic("out of memory");
    double d = lu_factor(a, n, perm);
    for (int64_t i = 0; i < n && d != 0.0; i++) d *= a[i * n + i];
    la_release(a);
    free(perm);
    return mim_float(d);
}

/* the factors of a, or a stop when it is singular */
static double *lu_or_stop(mim_val *m, int64_t *n, int *as_rows, int64_t **perm, const char *fn) {
    double *a = la_square(m, n, as_rows, fn);
    double big = la_big(a, *n * *n);
    *perm = (int64_t *)malloc(sizeof(int64_t) * (size_t)(*n ? *n : 1));
    if (!*perm) mim_panic("out of memory");
    if (lu_factor(a, *n, *perm) == 0 || !lu_regular(a, *n, big)) {
        la_release(a);
        free(*perm);
        la_fail(fn, "the matrix is singular (it has no inverse, the system no single solution)");
    }
    return a;
}

/* linalg::solve(a, b): x with a ⊠ x = b; b a vector, or a matrix whose
 * columns are each solved */
static mim_val *la_solve(mim_val *m, mim_val *b, const char *fn) {
    int64_t n, *perm;
    int as_rows;
    double *a = lu_or_stop(m, &n, &as_rows, &perm, fn);
    mim_val *r;
    if (b && b->rank == 1 && la_real(b)) {
        if (b->len != n) {
            char buf[160];
            snprintf(buf, sizeof buf, "the matrix has %lld rows, the right-hand side %lld numbers", (long long)n, (long long)b->len);
            la_fail(fn, buf);
        }
        double *x = (double *)malloc(sizeof(double) * (size_t)(n ? n : 1));
        if (!x) mim_panic("out of memory");
        for (int64_t i = 0; i < n; i++) x[i] = getf(b, perm[i]);
        lu_subst(a, n, x, 1);
        r = la_vec(x, n);
        free(x);
    } else {
        int64_t br, bc;
        int b_rows;
        double *y = la_matrix(b, &br, &bc, &b_rows, fn);
        if (br != n) {
            char buf[160];
            snprintf(buf, sizeof buf, "the matrix has %lld rows, the right-hand side %lld", (long long)n, (long long)br);
            la_fail(fn, buf);
        }
        double *x = la_alloc(n * bc);
        for (int64_t i = 0; i < n; i++) memcpy(x + i * bc, y + perm[i] * bc, sizeof(double) * (size_t)bc);
        for (int64_t c = 0; c < bc; c++) lu_subst(a, n, x + c, bc);
        r = la_out(x, n, bc, as_rows && b_rows);
        la_release(x);
        la_release(y);
    }
    la_release(a);
    free(perm);
    return r;
}

mim_val *mim_std_linalg_solve(mim_val *m, mim_val *b) { return la_solve(m, b, "linalg::solve"); }

/* `b ⌹ a` (the prelude checks the shapes first, with ⌹'s own messages) */
mim_val *mim_std_linalg___solve_as(mim_val *m, mim_val *b, mim_val *what) { return la_solve(m, b, str_arg(what, "⌹")); }

/* linalg::inv(a) */
static mim_val *la_inv(mim_val *m, const char *fn) {
    int64_t n, *perm;
    int as_rows;
    double *a = lu_or_stop(m, &n, &as_rows, &perm, fn);
    double *x = la_zeros(n * n);
    for (int64_t i = 0; i < n; i++) x[i * n + perm[i]] = 1.0;
    for (int64_t c = 0; c < n; c++) lu_subst(a, n, x + c, n);
    mim_val *r = la_out(x, n, n, as_rows);
    la_release(a);
    la_release(x);
    free(perm);
    return r;
}

mim_val *mim_std_linalg_inv(mim_val *m) { return la_inv(m, "linalg::inv"); }
mim_val *mim_std_linalg___inv_as(mim_val *m, mim_val *what) { return la_inv(m, str_arg(what, "⌹")); }

/* linalg::__lu_solve(l, u, p, b): b solved with the factors linalg::lu gave */
/* row i of an n × n matrix of f64 read where it is (a list of rows of f64
 * or one made by ⥊); NULL: not one (its numbers are copied instead) */
static const double **la_rows_of(const mim_val *m, int64_t n) {
    int rows = m && m->rank == 1 && m->dtype == MIM_BOXED && m->len == n;
    int shaped = m && m->rank == 2 && m->dtype == MIM_F64 && dim_of(m, 0) == n && dim_of(m, 1) == n;
    if (!rows && !shaped) return NULL;
    if (rows)
        for (int64_t i = 0; i < n; i++) {
            const mim_val *r = ((mim_val *const *)m->data)[i];
            if (!r || r->rank != 1 || r->dtype != MIM_F64 || r->len != n) return NULL;
        }
    const double **p = (const double **)malloc(sizeof(double *) * (size_t)(n ? n : 1));
    if (!p) mim_panic("out of memory");
    for (int64_t i = 0; i < n; i++) p[i] = rows ? (const double *)((mim_val *const *)m->data)[i]->data : (const double *)m->data + i * n;
    return p;
}

mim_val *mim_std_linalg___lu_solve(mim_val *lm, mim_val *um, mim_val *pm, mim_val *b) {
    int64_t n = lm && lm->rank == 2 ? dim_of(lm, 0) : lm ? lm->len : 0;
    /* the factors read in place (no copy of two matrices to solve once) */
    const double **L = la_rows_of(lm, n), **U = la_rows_of(um, n);
    double *lc = NULL, *uc = NULL;
    if (!L || !U) {
        int64_t n2;
        int as_rows, as_rows2;
        lc = la_square(lm, &n, &as_rows, "linalg::lu_solve");
        uc = la_square(um, &n2, &as_rows2, "linalg::lu_solve");
        if (n2 != n) la_fail("linalg::lu_solve", "the factors and the right-hand side differ in size");
        free(L);
        free(U);
        L = (const double **)malloc(sizeof(double *) * (size_t)(n ? n : 1));
        U = (const double **)malloc(sizeof(double *) * (size_t)(n ? n : 1));
        if (!L || !U) mim_panic("out of memory");
        for (int64_t i = 0; i < n; i++) {
            L[i] = lc + i * n;
            U[i] = uc + i * n;
        }
    }
    if (!pm || pm->rank != 1 || pm->len != n || !b || b->rank != 1 || !la_real(b) || b->len != n)
        la_fail("linalg::lu_solve", "the factors and the right-hand side differ in size");
    double *x = (double *)malloc(sizeof(double) * (size_t)(n ? n : 1));
    if (!x) mim_panic("out of memory");
    for (int64_t i = 0; i < n; i++) {
        int64_t p = geti(pm, i);
        if (p < 0 || p >= n) la_fail("linalg::lu_solve", "the permutation is not one of the rows");
        x[i] = getf(b, p);
    }
    /* L y = P b (L's diagonal is ones), then U x = y */
    for (int64_t i = 0; i < n; i++) {
        double s = x[i];
        const double *row = L[i];
        for (int64_t c = 0; c < i; c++) s -= row[c] * x[c];
        x[i] = s;
    }
    for (int64_t i = n - 1; i >= 0; i--) {
        double s = x[i];
        const double *row = U[i];
        for (int64_t c = i + 1; c < n; c++) s -= row[c] * x[c];
        x[i] = s / row[i];
    }
    mim_val *r = la_vec(x, n);
    free(L);
    free(U);
    if (lc) la_release(lc);
    if (uc) la_release(uc);
    free(x);
    return r;
}

/* linalg::cholesky(a): L, lower triangular, with L ⊠ ⍉ L = a (a symmetric
 * and positive definite; only its lower triangle is read) */
mim_val *mim_std_linalg_cholesky(mim_val *m) {
    int64_t n;
    int as_rows;
    double *a = la_square(m, &n, &as_rows, "linalg::cholesky");
    double *l = la_zeros(n * n);
    for (int64_t j = 0; j < n; j++) {
        double s = a[j * n + j];
        for (int64_t k = 0; k < j; k++) s -= l[j * n + k] * l[j * n + k];
        if (!(s > 0.0)) {
            la_release(a);
            la_release(l);
            la_fail("linalg::cholesky", "the matrix is not positive definite");
        }
        double d = sqrt(s);
        l[j * n + j] = d;
        for (int64_t i = j + 1; i < n; i++) {
            double t = a[i * n + j];
            const double *li = l + i * n, *lj = l + j * n;
            for (int64_t k = 0; k < j; k++) t -= li[k] * lj[k];
            l[i * n + j] = t / d;
        }
    }
    mim_val *r = la_out(l, n, n, as_rows);
    la_release(a);
    la_release(l);
    return r;
}

/* linalg::qr(a): [Q, R] with Q ⊠ R = a, Q's columns orthonormal (r × k,
 * k the smaller of a's sizes) and R upper triangular (k × c), by
 * Householder reflections; R's diagonal made ≥ 0 */
mim_val *mim_std_linalg___qr(mim_val *m) {
    int64_t r, c;
    int as_rows;
    double *a = la_matrix(m, &r, &c, &as_rows, "linalg::qr");
    int64_t k = r < c ? r : c;
    /* the reflectors, one a column: v_j over rows j … r - 1 */
    double *v = la_zeros(r * k);
    double *beta = (double *)calloc((size_t)(k ? k : 1), sizeof(double));
    if (!v || !beta) mim_panic("out of memory");
    for (int64_t j = 0; j < k; j++) {
        double norm = 0.0;
        for (int64_t i = j; i < r; i++) norm = hypot(norm, a[i * c + j]);
        if (norm == 0.0) continue;
        double alpha = a[j * c + j] > 0 ? -norm : norm;
        double vv = 0.0;
        for (int64_t i = j; i < r; i++) {
            double x = a[i * c + j] - (i == j ? alpha : 0.0);
            v[i * k + j] = x;
            vv += x * x;
        }
        if (vv == 0.0) continue;
        beta[j] = 2.0 / vv;
        /* a ← (I − β v vᵀ) a, columns j … c - 1 */
        for (int64_t q = j; q < c; q++) {
            double s = 0.0;
            for (int64_t i = j; i < r; i++) s += v[i * k + j] * a[i * c + q];
            s *= beta[j];
            for (int64_t i = j; i < r; i++) a[i * c + q] -= s * v[i * k + j];
        }
    }
    /* Q: the reflectors applied to the first k columns of the identity,
     * last first */
    double *q = la_zeros(r * k);
    double *rr = la_zeros(k * c);
    if (!q || !rr) mim_panic("out of memory");
    for (int64_t i = 0; i < k; i++) q[i * k + i] = 1.0;
    for (int64_t j = k - 1; j >= 0; j--) {
        if (beta[j] == 0.0) continue;
        for (int64_t col = 0; col < k; col++) {
            double s = 0.0;
            for (int64_t i = j; i < r; i++) s += v[i * k + j] * q[i * k + col];
            s *= beta[j];
            for (int64_t i = j; i < r; i++) q[i * k + col] -= s * v[i * k + j];
        }
    }
    for (int64_t i = 0; i < k; i++)
        for (int64_t j = i; j < c; j++) rr[i * c + j] = a[i * c + j];
    /* a negative diagonal of R: that row of R and column of Q negated */
    for (int64_t i = 0; i < k; i++)
        if (rr[i * c + i] < 0.0) {
            for (int64_t j = i; j < c; j++) rr[i * c + j] = -rr[i * c + j];
            for (int64_t t = 0; t < r; t++) q[t * k + i] = -q[t * k + i];
        }
    mim_val *parts[2] = {la_out(q, r, k, as_rows), la_out(rr, k, c, as_rows)};
    la_release(a);
    la_release(v);
    free(beta);
    la_release(q);
    la_release(rr);
    return list_take(2, parts);
}

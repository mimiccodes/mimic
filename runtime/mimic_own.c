/* Lists and maps handed over by compiled code at their last use, changed in
 * place: `push`, `put` and `concat` of a value the compiled code owns there
 * (the compiler calls these instead of mim_std_push_own and the others).
 *
 * At the very end of the runtime: a function added earlier in it moved the
 * code of every function after it, which on some machines changed the speed
 * of programs that never call it. */

/* a list of values held by reference (strings, records, lists, …), held
 * once: its slots can change in place, each holding a reference of its own */
static int own_handles(const mim_val *xs) {
    return xs && xs->rank == 1 && xs->dtype == MIM_BOXED && __atomic_load_n(&xs->rc, __ATOMIC_ACQUIRE) == 1;
}

/* push(xs, x), xs owned: a list of references held once grows in place
 * (before, a list of strings or records was copied at every push) */
mim_val *mim_take_push(mim_val *xs, mim_val *x) {
    if (own_handles(xs) && x && x != xs) {
        int64_t n = xs->len;
        xs = grow_owned(xs, n + 1);
        mim_retain(x);
        ((mim_val **)xs->data)[n] = x;
        return xs;
    }
    return mim_std_push_own(xs, x);
}

/* put(xs, i, v), xs owned: a list of references held once, or a map held
 * once (as `m[k] = v` changes one), changed in place */
mim_val *mim_take_put(mim_val *xs, mim_val *k, mim_val *v) {
    if (own_handles(xs) && v && v != xs && k && k->rank == 0 && IS_INTDT(k->dtype)) {
        int64_t i = geti(k, 0);
        if (i >= 0 && i < xs->len) {
            mim_val **slot = (mim_val **)xs->data + i;
            mim_val *old = *slot;
            mim_retain(v);
            *slot = v;
            mim_release(old);
            return xs;
        }
    }
    if (xs && xs->dtype == MIM_MAP && v != xs && __atomic_load_n(&xs->rc, __ATOMIC_ACQUIRE) == 1) {
        mim_val *slot = xs;
        mim_set_index(&slot, k, v);
        return slot;
    }
    return mim_std_put_own(xs, k, v);
}

/* concat(xs, ys), xs owned: a list of references held once grows in place
 * by ys's references (a list of texts, records or lists put together piece
 * by piece, as `flatten(⍳ n ¨ f)` does, was copied whole for each piece) */
mim_val *mim_take_concat(mim_val *xs, mim_val *ys) {
    if (own_handles(xs) && ys && ys != xs && ys->rank == 1 && (ys->dtype == MIM_BOXED || ys->len == 0)) {
        int64_t n = xs->len, m = ys->len;
        if (m == 0) return xs;
        xs = grow_owned(xs, n + m);
        mim_val **d = (mim_val **)xs->data + n, **s = (mim_val **)ys->data;
        for (int64_t j = 0; j < m; j++) {
            mim_retain(s[j]);
            d[j] = s[j];
        }
        return xs;
    }
    return mim_std_concat_own(xs, ys);
}

/* xs[i] = v on a variable's list: the list (owned) in, the list out (a
 * copy when it was shared), so the compiled code keeps the variable in a
 * register instead of handing the runtime its address */
mim_val *mim_set_index_v(mim_val *xs, mim_val *i, mim_val *v) {
    mim_val *slot = xs;
    mim_set_index(&slot, i, v);
    return slot;
}

/* ==== short `¨`s: on one core unless worth sharing ======================
 * (here at the end of the runtime: added in the middle of it, these moved
 * the scheduler's code, and `fib`, which never maps, measured 20% slower on
 * one machine) */

/* What a `¨`'s function has cost per element (ns), by the function: a
 * small table, written without locks (a torn or lost entry only means one
 * more timing). */
typedef struct { void *key; int64_t ns; } each_cost_slot;
/* allocated at the first short `¨` (as a 4 KB static array it moved every
 * global after it by a page, and `fib`, which never maps, measured 20%
 * slower on one core on one machine) */
static each_cost_slot *g_each_cost;

/* (the top bits of a 64-bit product: the low ones of the address product
 * repeat every 4 KB, and two loops 4 KB apart, taking each other's slot,
 * were each shared out blind every time) */
static unsigned each_slot(void *key) { return (unsigned)(((uint64_t)(uintptr_t)key * 0x9E3779B97F4A7C15ull) >> 56); }

static int64_t each_cost(void *key) {
    each_cost_slot *t = __atomic_load_n(&g_each_cost, __ATOMIC_ACQUIRE);
    if (!t) return 0;
    unsigned i = each_slot(key);
    void *k = __atomic_load_n(&t[i].key, __ATOMIC_RELAXED);
    /* (-1: the slot is another loop's, so this one has been seen before) */
    if (k != key) return k ? -1 : 0;
    return __atomic_load_n(&t[i].ns, __ATOMIC_RELAXED);
}

static void each_cost_put(void *key, int64_t ns) {
    each_cost_slot *t = __atomic_load_n(&g_each_cost, __ATOMIC_ACQUIRE);
    if (!t) {
        each_cost_slot *n = (each_cost_slot *)calloc(256, sizeof(each_cost_slot));
        if (!n) return;
        each_cost_slot *expected = NULL;
        if (__atomic_compare_exchange_n(&g_each_cost, &expected, n, 0, __ATOMIC_ACQ_REL, __ATOMIC_ACQUIRE)) t = n;
        else {
            free(n);
            t = expected;
        }
    }
    unsigned i = each_slot(key);
    __atomic_store_n(&t[i].ns, ns < 1 ? 1 : ns, __ATOMIC_RELAXED);
    __atomic_store_n(&t[i].key, key, __ATOMIC_RELAXED);
}

/* The first chunk (from element 0) of a `¨` shared out for the first time,
 * timed, whichever thread runs it: what the function costs per element.
 * (No thread-local flag: adding one moved the scheduler's thread-locals,
 * and `fib`, which never maps, measured 20% slower on one machine.) */
typedef struct {
    void (*f)(void *, int64_t, int64_t);
    void *ctx;
    int64_t ns; /* per element, once timed */
} probe_ctx;

static void probe_range(void *c, int64_t lo, int64_t hi) {
    probe_ctx *p = (probe_ctx *)c;
    if (lo != 0) {
        p->f(p->ctx, lo, hi);
        return;
    }
    struct timespec a, b;
    clock_gettime(CLOCK_MONOTONIC, &a);
    p->f(p->ctx, lo, hi);
    clock_gettime(CLOCK_MONOTONIC, &b);
    int64_t spent = (int64_t)(b.tv_sec - a.tv_sec) * 1000000000 + (b.tv_nsec - a.tv_nsec);
    p->ns = hi > lo ? (spent / (hi - lo) > 0 ? spent / (hi - lo) : 1) : 0;
}

/* How many elements a chunk of a `¨` shared out takes, when its function
 * has cost `per` ns an element (0: not known yet): about 16 chunks a
 * thread, so the load balances (an efficiency core takes fewer), but a
 * chunk of about 10 us of work at least while there are 4 a thread: each
 * chunk is claimed on a counter every thread shares, and a chunk of a few
 * cheap elements writes the same cache line as its neighbours. */
static int64_t each_grain(int64_t n, int64_t per) {
    int64_t g = fine_grain(n);
    if (g_grain_forced || per <= 0) return g;
    int64_t want = 10000 / per + 1;
    int64_t most = n / ((int64_t)g_nthreads * 4);
    if (want > most) want = most;
    return want > g ? want : g;
}

/* A pure `¨` of the function `key` over n elements. A long list goes in
 * fine chunks over every core, as always, and so does a short one the
 * first time (up to a chunk, 16,384), while its cost per element is timed.
 * After that a short list is shared out only when that is worth waking the
 * pool for at the cost seen, else it runs here, timed as it goes (1, 2, 4,
 * … elements, and shared out if it turns out costly after all). (Sent
 * straight to the pool every time, the 9-element `¨`s of a sudoku check
 * woke every thread 27,000 times in 20,000 grids, and ran 6x slower on 12
 * cores than on one. Timed before sharing every time instead, a few costly
 * elements, such as 25 searches done once, ran the first alone.) The pace
 * while timing leaves the first element out once there are more: one
 * element alone says little (a cold cache, a page written the first time,
 * an interrupt), nor do a few microseconds (a call of the loop costs some
 * hundreds of ns of its own): a 499-row convolution of 0.2 us rows, shared
 * out whenever its first rows happened to take 0.5 us each, ran 1.9x
 * slower on 12 cores than on one, and a 64-row one 3x. The first alone
 * shares the rest only when it is clearly heavy (20 us). */
static void each_par(int64_t n, void (*range)(void *, int64_t, int64_t), void *ctx, void *key) {
    if (n > mim_grain || n == 1 || g_nthreads <= 1 || t_in_parallel) {
        parallel_for_grain(n, fine_grain(n), range, ctx);
        return;
    }
    int64_t per = each_cost(key);
    /* (a loop never seen goes to the pool at once, timed there; one whose
     * slot another loop holds is timed here, or the two would each be
     * shared out blind every time. Fewer elements than threads are timed
     * here too: shared out, each runs its own parallel work on one core,
     * while here a costly one runs it over all of them; ui's diff of a
     * screen's 2 parts, one a 10,000-row list, ran that list on one core
     * every frame, 19% slower on 4 threads than before) */
    if (n >= g_nthreads && (per == 0 || (per > 0 && each_worth_sharing(per, 1, n)))) {
        probe_ctx p = {range, ctx, 0};
        parallel_for_grain(n, each_grain(n, per), probe_range, &p);
        if (p.ns) each_cost_put(key, p.ns);
        return;
    }
    struct timespec a, b;
    clock_gettime(CLOCK_MONOTONIC, &a);
    int64_t done = 0, step = 1, first = 0;
    while (done < n) {
        int64_t hi = done + step < n ? done + step : n;
        range(ctx, done, hi);
        done = hi;
        clock_gettime(CLOCK_MONOTONIC, &b);
        int64_t spent = (int64_t)(b.tv_sec - a.tv_sec) * 1000000000 + (b.tv_nsec - a.tv_nsec);
        if (done == n) {
            each_cost_put(key, spent / n);
            return;
        }
        if (done == 1) first = spent;
        int64_t pace = done == 1 ? (spent > 20000 ? spent : 0) : spent > 5000 ? (spent - first) / (done - 1) : 0;
        /* (one element left runs here: alone in the pool it would gain
         * nothing, and lose its own parallel work) */
        if (pace > 0 && n - done > 1 && each_worth_sharing(pace, 1, n - done)) {
            each_cost_put(key, pace);
            timed_ctx c = {range, ctx, done};
            parallel_for_grain(n - done, each_grain(n - done, pace), timed_range, &c);
            return;
        }
        step *= 2;
    }
}

/* A compiled loop whose elements may each be much work (they call into
 * recursion, or loop over arrays of their own): shared out as a short
 * `¨` is, by what the loop has cost per element before (each_par), the
 * loop itself the key. Many elements go in fine chunks, as each may be
 * much work (bigmul's 60,000 columns went in 4 chunks of 16,384, a
 * triangle of work, so 4 cores at most did it). */
void mim_par_for_timed(int64_t n, void (*f)(void *, int64_t, int64_t), void *ctx) {
    if (n <= 0) return;
    if (n == 1 || g_nthreads <= 1 || t_in_parallel) {
        f(ctx, 0, n);
        return;
    }
    each_par(n, f, ctx, (void *)f);
}

/* A compiled kernel (a fused map, reduction or scan) over n elements in
 * chunks of `grain`: shared out only when its work is worth waking the
 * pool for (kernel_worth_sharing), by what it has cost
 * per element before, the kernel the key. The chunks are the same either
 * way (a reduction's result never depends on where its chunks ran), so on
 * this thread they simply run in order. The cost is the time of the whole
 * pass, on this thread, or summed over the chunks on the pool (a pass's
 * first chunk alone misjudged `gauss`, whose first rows are only copied);
 * the first pass goes to the pool, as always. (Sharing out every pass over
 * more than 16,384 elements made `knapsack`'s 2,000 rows of 100,001 cheap
 * cells, about 30 us of work each, 30% slower on 4 threads than on one,
 * and `catalan`'s sums 10%, on GitHub's Linux runner.) With
 * MIMIC_PAR_GRAIN set, every pass is shared out, as the tests of the
 * parallel paths need. */
typedef struct {
    void *key;
    int64_t per;   /* ns per 1,024 elements on one thread; 0: not known */
    int64_t pool;  /* … summed over the chunks of the last pass on the pool */
    int64_t infl;  /* how much more that sum is than one thread's time, x1024 */
    int64_t skips; /* passes on the pool not timed since the last timed */
    int32_t here;  /* the last pass ran on this thread */
    int32_t tried; /* a pass has run on this thread */
} kernel_slot;
static kernel_slot *g_kernel_tab;

static int64_t kernel_now(void) {
    struct timespec a;
    clock_gettime(CLOCK_MONOTONIC, &a);
    return (int64_t)a.tv_sec * 1000000000 + a.tv_nsec;
}

/* The kernel's slot, taken over (its cost forgotten) when another kernel
 * held it; NULL without memory. (Written without locks: a torn entry only
 * costs one pass a wrong choice.) */
static kernel_slot *kernel_slot_of(void *key) {
    kernel_slot *t = __atomic_load_n(&g_kernel_tab, __ATOMIC_ACQUIRE);
    if (!t) {
        kernel_slot *n = (kernel_slot *)calloc(256, sizeof(kernel_slot));
        if (!n) return NULL;
        kernel_slot *expected = NULL;
        if (__atomic_compare_exchange_n(&g_kernel_tab, &expected, n, 0, __ATOMIC_ACQ_REL, __ATOMIC_ACQUIRE)) t = n;
        else {
            free(n);
            t = expected;
        }
    }
    kernel_slot *s = &t[each_slot(key)];
    if (s->key != key) {
        s->key = key;
        s->per = s->pool = 0;
        s->infl = 1024;
        s->skips = 0;
        s->here = s->tried = 0;
    }
    return s;
}

/* each chunk on the pool timed, the times summed */
typedef struct {
    mim_task f;
    void *ctx;
    int64_t spent; /* atomic */
} kernel_timed_ctx;

static void kernel_timed(void *c, int64_t lo, int64_t hi) {
    kernel_timed_ctx *k = (kernel_timed_ctx *)c;
    int64_t a = kernel_now();
    k->f(k->ctx, lo, hi);
    __atomic_add_fetch(&k->spent, kernel_now() - a, __ATOMIC_RELAXED);
}

/* `ns` of work in `chunks` chunks: worth waking the pool for? At least
 * 30 us, and 12 us for each thread that gets some: on GitHub's runners a
 * `knapsack` row of 30 us ran slower on 4 threads of Linux than on one,
 * one of 50 us faster on 3 of macOS. */
static int kernel_worth_sharing(int64_t ns, int64_t chunks) {
    int64_t k = chunks < g_nthreads ? chunks : g_nthreads;
    return ns > 30000 && ns > 12000 * k;
}

static void kernel_par(int64_t n, int64_t grain, mim_task f, void *ctx, int contig) {
    if (n <= 0) return;
    if (grain < 1) grain = 1;
    int64_t nchunks = (n + grain - 1) / grain;
    kernel_slot *s = NULL;
    if (nchunks > 1 && g_nthreads > 1 && !t_in_parallel && !g_grain_forced) s = kernel_slot_of((char *)(void *)f + 1);
    if (!s) {
        if (contig) par_for_contig(n, grain, f, ctx);
        else parallel_for_grain(n, grain, f, ctx);
        return;
    }
    int64_t per = s->per, spent;
    int64_t est = per * (n / 1024) + per * (n % 1024) / 1024;
    if (per && kernel_worth_sharing(est / 2, nchunks) && ++s->skips < 16) {
        /* (clearly worth it: its chunks timed only every 16th pass, the
         * clock read twice a chunk costing `floyd`'s 40 chunks of 16,384
         * cheap elements a pass a few percent) */
        if (contig) par_for_contig(n, grain, f, ctx);
        else parallel_for_grain(n, grain, f, ctx);
        return;
    }
    s->skips = 0;
    /* (a quarter either way before the choice changes: a cost near the
     * line does not switch it every pass. The first pass that is not
     * clearly worth sharing runs here once, whatever the sum on the pool
     * said: two threads on one core, as on GitHub's x86 runners, each run
     * slower, and the sum overstates the work, `knapsack`'s rows by half) */
    int pool = !per || kernel_worth_sharing(est / 2, nchunks) || (s->tried && kernel_worth_sharing(s->here ? est * 4 / 5 : est * 5 / 4, nchunks));
    s->here = !pool;
    if (pool) {
        kernel_timed_ctx k = {f, ctx, 0};
        if (contig) par_for_contig(n, grain, kernel_timed, &k);
        else parallel_for_grain(n, grain, kernel_timed, &k);
        spent = k.spent;
    } else {
        int saved = t_in_parallel;
        t_in_parallel = 1; /* as on the pool: nothing inside it shares out */
        int64_t a = kernel_now();
        for (int64_t lo = 0; lo < n; lo += grain) f(ctx, lo, lo + grain < n ? lo + grain : n);
        spent = kernel_now() - a;
        t_in_parallel = saved;
    }
    int64_t now = spent / n * 1024 + spent % n * 1024 / n;
    if (now < 1) now = 1;
    if (pool) {
        s->pool = now;
        now = now * 1024 / s->infl;
    } else {
        s->tried = 1;
        /* (the pool's sum against this thread's time, when both are known) */
        if (s->pool) {
            int64_t r = s->pool * 1024 / now;
            s->infl = r < 1024 ? 1024 : r > 4096 ? 4096 : r;
        }
    }
    if (now < 1) now = 1;
    /* (half the last cost, half this pass's: one slow pass, an interrupt
     * or a page faulted in, moves it only half way) */
    s->per = per ? (per + now) / 2 : now;
}

/* After timing the first `done` elements (`spent` ns): is the rest, `left`
 * elements at that pace, worth sharing out? Waking the pool costs tens of
 * microseconds, and more the more threads it wakes (each one it wakes takes
 * the lock): at least 50 us of work, and 20 us for each thread that would
 * get some. */
static int each_worth_sharing(int64_t spent, int64_t done, int64_t left) {
    int64_t rest = spent / done * left;
    int64_t k = left < g_nthreads ? left : g_nthreads;
    return rest > 50000 && rest > 20000 * k;
}

/* join(⍳ n ¨ f, sep) with f a pure function of the program's own: its
 * pieces are appended as they are made, the loop timed from element 16
 * (the clock read into *t0 there) and checked at elements 32, 64, … Once
 * the pieces left would take long enough at the pace so far, they are made
 * on the thread pool and appended in order (mim_text_join_rest). Shared
 * out, a piece costs about 20 ns more than appended as it is made (kept in
 * a list, copied, freed after), so a piece made by a few operations stays
 * in the loop on any number of threads: `aho`'s and `kmp`'s 2 million
 * pieces (a word and a space each) took 27 ms in the loop and 47 ms mapped
 * on 4 threads on GitHub's Linux runner, where `wordfreq`'s million words,
 * each joined from syllables, gain from the pool. The first 16 pieces and
 * the first 50 us say little (a cold cache, the text's first growths) and
 * are not judged by. With MIMIC_PAR_GRAIN set, the rest is always shared
 * out, as the tests of the parallel paths need. */
int32_t mim_join_share(int64_t *t0, int64_t done, int64_t n) {
    if (g_nthreads <= 1 || t_in_parallel || n - done < 2) return 0;
    if (g_grain_forced) return 1;
    int64_t now = kernel_now();
    if (done <= 16) {
        *t0 = now;
        return 0;
    }
    int64_t spent = now - *t0, timed = done - 16;
    if (spent < 50000) return 0;
    int64_t t = g_nthreads, pace = spent / timed;
    /* what the other threads save of each piece against its extra 20 ns */
    if (pace * (t - 1) < 20 * t) return 0;
    return each_worth_sharing(spent, timed, n - done);
}

typedef struct {
    mim_val *f;
    mim_val **out;
    int64_t from;
    int64_t *at;     /* where each piece's separator starts in the text */
    char *to;        /* the text's bytes */
    const mim_val *sep;
} join_rest_ctx;

static void join_rest_range(void *c, int64_t lo, int64_t hi) {
    join_rest_ctx *k = (join_rest_ctx *)c;
    for (int64_t i = lo; i < hi; i++) {
        mim_val *e = mim_int(i + k->from);
        k->out[i] = mim_call(k->f, 1, &e);
        mim_release(e);
    }
}

/* each piece (and the separator before it) copied to its place, then let
 * go, on the thread that copies it */
static void join_copy_range(void *c, int64_t lo, int64_t hi) {
    join_rest_ctx *k = (join_rest_ctx *)c;
    int64_t s = k->sep->len;
    for (int64_t i = lo; i < hi; i++) {
        char *to = k->to + k->at[i];
        if (i + k->from > 0) {
            memcpy(to, k->sep->data, (size_t)s);
            to += s;
        }
        memcpy(to, k->out[i]->data, (size_t)k->out[i]->len);
        mim_release(k->out[i]);
    }
}

/* The pieces from `from` on, made on the pool, appended to acc (owned,
 * held once, the loop's text) in order: their places worked out first, the
 * text grown once, then the copies and the frees on the pool as well, so
 * only the sum of their lengths is done here, one piece at a time. */
mim_val *mim_text_join_rest(mim_val *acc, mim_val *f, mim_val *sep, int64_t from, int64_t n) {
    int64_t m = n - from;
    if (m <= 0) return acc;
    mim_val **out = (mim_val **)malloc(sizeof(mim_val *) * (size_t)m);
    int64_t *at = (int64_t *)malloc(sizeof(int64_t) * (size_t)m);
    if (!out || !at) mim_panic("out of memory");
    join_rest_ctx c = {f, out, from, at, NULL, sep};
    parallel_for_grain(m, fine_grain(m), join_rest_range, &c);
    int64_t total = acc->len;
    for (int64_t k = 0; k < m; k++) {
        at[k] = total;
        total += (from + k > 0 ? sep->len : 0) + out[k]->len;
    }
    if (payload_bytes(MIM_CHAR, total) <= text_room(acc)) acc->len = total;
    else acc = grow_owned(acc, total);
    acc->data[total] = 0;
    c.to = (char *)acc->data;
    parallel_for_grain(m, fine_grain(m), join_copy_range, &c);
    free(at);
    free(out);
    return acc;
}

/* ==== a crash said, and the output so far kept ===========================
 * A program that crashes (a bad memory access, a stack overflow) used to
 * lose what it had printed but not yet flushed, so the crash looked as if it
 * came earlier than it did. The handler flushes, names the signal, and
 * raises it again (the exit status stays the signal's). An alarm first: a
 * crash inside printf holds stdout's lock, and the flush must not hang. */
#if !defined(__wasi__)
/* (compiled as they are, not optimised: they run once, as the program
 * dies, and every release build compiles them; cold.rs leaves a function
 * that asks for this alone) */
#if defined(__clang__)
#define MIM_CRASH_FN __attribute__((cold, noinline, optnone))
#else
#define MIM_CRASH_FN __attribute__((cold, noinline))
#endif
/* (its parts inside it: one function, as the report was before it named
 * the function, so a program's count of functions stays, lib.rs's split) */
#define MIM_CRASH_PART static inline __attribute__((always_inline))
/* Where each of the program's own functions is written: `symbol\0file:
 * line\0` for each, an empty name ending it (codegen's emit_fn_places,
 * which takes the place of this empty one, weak, for what is linked without
 * a program, such as a net) */
__attribute__((weak)) const char mim_fn_places[1] = {0};
/* The length of a symbol's name without what the compiler added after it:
 * a part (`$lambda3.12`, `$typed`) or the suffix of a local symbol made
 * global when the module was written in parts (`.mim`, or `.mim.` and 16
 * hex digits for a variable of the cache of machine code: shim.cpp) */
MIM_CRASH_PART size_t crash_base_len(const char *sym) {
    size_t n = strcspn(sym, "$");
    for (size_t k = 0; k + 4 <= n; k++)
        if (memcmp(sym + k, ".mim", 4) == 0 && (k + 4 == n || sym[k + 4] == '.')) return k;
    return n;
}
/* A Mimic function's symbol as the source names it:
 * `_mimic_app__main__down` → `main::down`, `…$lambda3.12` →
 * `main::down::lambda@12`, `…$kernel2.8` → `…::kernel@8`, and where it is
 * written (`main.mim:3`; a lambda's or a kernel's own line) into `place`,
 * when the program's table has it. Other symbols (the runtime's, C's) stay
 * as they are. */
MIM_CRASH_PART void crash_pretty(const char *sym, char *out, size_t cap, char *place, size_t pcap) {
    /* (ELF and COFF keep the compiler's `_mimic_…`; Mach-O adds one `_`
     * more, taken off already) */
    place[0] = 0;
    size_t base = crash_base_len(sym);
    /* the table's name for it (`main` is the C `main`, main::main), the
     * `_`s in front left out on both sides (dladdr takes Mach-O's off) */
    const char *file = NULL;
    const char *t = mim_fn_places, *bare = sym;
    size_t bare_len = base;
    while (bare_len && *bare == '_') bare++, bare_len--;
    if (t)
        while (*t) {
            size_t n = strlen(t);
            const char *at = t + n + 1, *k = t;
            while (*k == '_') k++, n--;
            if (n == bare_len && memcmp(k, bare, n) == 0) {
                file = at;
                break;
            }
            t = at + strlen(at) + 1;
        }
    const char *s = sym;
    if (s[0] == '_') s++;
    if (strncmp(s, "mimic_", 6) != 0 || cap < 8) {
        snprintf(out, cap, "%s", sym);
        if (file) snprintf(place, pcap, "%s", file);
        return;
    }
    const char *p = s + 6, *end = sym + base;
    /* (after the package's name) */
    const char *first = strstr(p, "__");
    if (first && first < end) p = first + 2;
    size_t o = 0;
    while (p < end && o + 3 < cap) {
        if (p[0] == '_' && p + 1 < end && p[1] == '_') {
            out[o++] = ':';
            out[o++] = ':';
            p += 2;
        } else
            out[o++] = *p++;
    }
    out[o] = 0;
    /* the innermost part the compiler made (a lambda's `$box` is the lambda) */
    static const char *kinds[] = {"kernel", "lambda", "each", "into", "chain", "task"};
    const char *kind = NULL, *line = NULL;
    for (const char *seg = strchr(sym, '$'); seg; seg = strchr(seg + 1, '$'))
        for (int k = 0; k < 6; k++)
            if (strncmp(seg + 1, kinds[k], strlen(kinds[k])) == 0) {
                kind = kinds[k];
                const char *dot = strchr(seg + 1, '.'), *next = strchr(seg + 1, '$');
                line = dot && (!next || dot < next) ? dot + 1 : NULL;
                break;
            }
    size_t ln = 0;
    while (line && line[ln] >= '0' && line[ln] <= '9') ln++;
    if (file) {
        /* (a part: the file, at the part's own line) */
        const char *colon = strrchr(file, ':');
        if (ln && colon)
            snprintf(place, pcap, "%.*s:%.*s", (int)(colon - file), file, (int)ln, line);
        else
            snprintf(place, pcap, "%s", file);
    }
    if (!kind) return;
    if (ln)
        snprintf(out + o, cap - o, "::%s@%.*s", kind, (int)ln, line);
    else
        snprintf(out + o, cap - o, "::%s", kind);
}
/* ", in main::down (main.mim:3)" for the function whose symbol is `sym`,
 * into `out` */
MIM_CRASH_PART void crash_where(const char *sym, char *out, size_t cap) {
    char name[256], place[256];
    crash_pretty(sym, name, sizeof name, place, sizeof place);
    if (place[0])
        snprintf(out, cap, ", in %s (%s)", name, place);
    else
        snprintf(out, cap, ", in %s", name);
}
#endif
#if defined(_WIN32)
/* The function at `pc` in this executable's COFF symbol table (kept in
 * release builds; `--size` strips it): the nearest function symbol below it
 * in the code section that holds it. */
MIM_CRASH_PART const char *crash_coff_name(uintptr_t pc, char *out, size_t cap) {
    const char *found = NULL;
    HMODULE self = GetModuleHandleW(NULL);
    wchar_t path[1024];
    DWORD len = GetModuleFileNameW(NULL, path, 1024);
    if (!self || len == 0 || len >= 1024) return NULL;
    HANDLE h = CreateFileW(path, GENERIC_READ, FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE, NULL, OPEN_EXISTING, 0, NULL);
    if (h == INVALID_HANDLE_VALUE) return NULL;
    LARGE_INTEGER size;
    HANDLE map = GetFileSizeEx(h, &size) ? CreateFileMappingW(h, NULL, PAGE_READONLY, 0, 0, NULL) : NULL;
    const uint8_t *m = map ? (const uint8_t *)MapViewOfFile(map, FILE_MAP_READ, 0, 0, 0) : NULL;
    uint64_t n = (uint64_t)size.QuadPart;
    if (m && n > sizeof(IMAGE_DOS_HEADER)) {
        const IMAGE_DOS_HEADER *dos = (const IMAGE_DOS_HEADER *)m;
        if (dos->e_magic == IMAGE_DOS_SIGNATURE && (uint64_t)dos->e_lfanew + sizeof(IMAGE_NT_HEADERS) <= n) {
            const IMAGE_NT_HEADERS *nt = (const IMAGE_NT_HEADERS *)(m + dos->e_lfanew);
            const IMAGE_FILE_HEADER *fh = &nt->FileHeader;
            const IMAGE_SECTION_HEADER *sec = IMAGE_FIRST_SECTION(nt);
            uint64_t syms = fh->PointerToSymbolTable, count = fh->NumberOfSymbols;
            uint64_t strs = syms + count * IMAGE_SIZEOF_SYMBOL;
            if (nt->Signature == IMAGE_NT_SIGNATURE && syms && strs + 4 <= n && (uint64_t)((const uint8_t *)(sec + fh->NumberOfSections) - m) <= n) {
                uint32_t rva = (uint32_t)(pc - (uintptr_t)self), best = 0;
                const char *bn = NULL;
                size_t bl = 0;
                for (uint64_t i = 0; i < count; i++) {
                    const IMAGE_SYMBOL *sy = (const IMAGE_SYMBOL *)(m + syms + i * IMAGE_SIZEOF_SYMBOL);
                    int sn = sy->SectionNumber;
                    if (sn > 0 && sn <= fh->NumberOfSections && (sec[sn - 1].Characteristics & IMAGE_SCN_CNT_CODE) &&
                        (sy->StorageClass == IMAGE_SYM_CLASS_EXTERNAL || sy->StorageClass == IMAGE_SYM_CLASS_STATIC)) {
                        uint32_t at = sec[sn - 1].VirtualAddress + sy->Value;
                        if (at <= rva && at >= best && rva < sec[sn - 1].VirtualAddress + sec[sn - 1].Misc.VirtualSize) {
                            /* its name: in the symbol (8 bytes at most) or the string table */
                            const char *nm = NULL;
                            size_t nl = 0;
                            if (sy->N.Name.Short) {
                                nm = (const char *)sy->N.ShortName;
                                while (nl < 8 && nm[nl]) nl++;
                            } else if (strs + sy->N.Name.Long < n) {
                                nm = (const char *)(m + strs + sy->N.Name.Long);
                                while (strs + sy->N.Name.Long + nl < n && nm[nl]) nl++;
                            }
                            /* (not a section's own symbol, `.text`) */
                            if (nm && nl && nm[0] != '.') {
                                best = at;
                                bn = nm;
                                bl = nl;
                            }
                        }
                    }
                    i += sy->NumberOfAuxSymbols;
                }
                if (bn) {
                    snprintf(out, cap, "%.*s", (int)(bl < cap ? bl : cap - 1), bn);
                    found = out;
                }
            }
        }
    }
    if (m) UnmapViewOfFile(m);
    if (map) CloseHandle(map);
    CloseHandle(h);
    return found;
}
MIM_CRASH_FN static LONG WINAPI crash_filter(EXCEPTION_POINTERS *e) {
    /* once: a fault while reporting one (or a second thread's) ends the
     * program with what was said so far */
    static LONG reporting = 0;
    if (InterlockedExchange(&reporting, 1)) return EXCEPTION_CONTINUE_SEARCH;
    DWORD c = e && e->ExceptionRecord ? e->ExceptionRecord->ExceptionCode : 0;
    fflush(stdout);
    const char *what = c == EXCEPTION_ACCESS_VIOLATION        ? "a bad memory access (an access violation)"
                     : c == EXCEPTION_STACK_OVERFLOW          ? "a stack overflow (a recursion too deep?)"
                     : c == EXCEPTION_INT_DIVIDE_BY_ZERO      ? "an arithmetic fault (an integer division by zero)"
                     : c == EXCEPTION_INT_OVERFLOW            ? "an arithmetic fault (an integer overflow)"
                     : c == EXCEPTION_ILLEGAL_INSTRUCTION     ? "an illegal instruction"
                     : c == EXCEPTION_PRIV_INSTRUCTION        ? "an illegal instruction (a privileged one)"
                     : c == EXCEPTION_IN_PAGE_ERROR           ? "a bad memory access (a page that could not be read)"
                     : c == EXCEPTION_ARRAY_BOUNDS_EXCEEDED   ? "a bad memory access (out of an array's bounds)"
                     : c == EXCEPTION_DATATYPE_MISALIGNMENT   ? "a bad memory access (misaligned)"
                                                              : "an exception";
    char msg[512], where[512];
    if (c == EXCEPTION_ACCESS_VIOLATION && e->ExceptionRecord->NumberParameters >= 2)
        snprintf(msg, sizeof msg, "mimic: the program crashed: %s at address 0x%llx (0x%08lX)", what, (unsigned long long)e->ExceptionRecord->ExceptionInformation[1], (unsigned long)c);
    else
        snprintf(msg, sizeof msg, "mimic: the program crashed: %s (0x%08lX)", what, (unsigned long)c);
    /* what happened first, then where, if it can be found: the report is
     * never lost to a failure while looking */
    fputs(msg, stderr);
    fflush(stderr);
    uintptr_t pc = e && e->ExceptionRecord ? (uintptr_t)e->ExceptionRecord->ExceptionAddress : 0;
    char sym[256];
    if (pc && crash_coff_name(pc, sym, sizeof sym)) {
        crash_where(sym, where, sizeof where);
        fputs(where, stderr);
    }
    fputs("\n", stderr);
    fflush(stderr);
    return EXCEPTION_CONTINUE_SEARCH;
}
static void mim_crash_handlers(void) {
    /* (room left on the stack for the report when it is the stack that ran
     * out, or Windows ends the program without running it) */
    ULONG room = 64 * 1024;
    SetThreadStackGuarantee(&room);
    SetUnhandledExceptionFilter(crash_filter);
}
#elif !defined(__wasi__)
#if (defined(__APPLE__) || defined(__linux__))
#define MIM_CRASH_NAMES 1
#include <dlfcn.h>
#include <signal.h>
#ifdef __APPLE__
#include <sys/ucontext.h>
#else
#include <ucontext.h>
#endif
#else
#define MIM_CRASH_NAMES 0
#endif
#if MIM_CRASH_NAMES
/* The crash named: the function it happened in (the nearest symbol below
 * the faulting instruction, from the executable's own symbol table) and,
 * for a fault near the stack pointer, a stack overflow. Only ever run once,
 * as the program dies: nothing here costs a running program anything. */
#include <fcntl.h>
#include <sys/stat.h>
#ifdef __linux__
#include <elf.h>
/* the function at `pc` in this executable's .symtab (Linux does not list
 * the executable's own functions for dladdr) */
MIM_CRASH_PART const char *crash_elf_name(uintptr_t pc, char *out, size_t cap) {
    int fd = open("/proc/self/exe", O_RDONLY);
    if (fd < 0) return NULL;
    struct stat st;
    const char *found = NULL;
    if (fstat(fd, &st) == 0 && st.st_size > (off_t)sizeof(Elf64_Ehdr)) {
        const uint8_t *m = (const uint8_t *)mmap(NULL, (size_t)st.st_size, PROT_READ, MAP_PRIVATE, fd, 0);
        if (m != MAP_FAILED) {
            const Elf64_Ehdr *eh = (const Elf64_Ehdr *)m;
            if (memcmp(eh->e_ident, ELFMAG, SELFMAG) == 0 && eh->e_ident[EI_CLASS] == ELFCLASS64 &&
                eh->e_shoff + (uint64_t)eh->e_shnum * sizeof(Elf64_Shdr) <= (uint64_t)st.st_size) {
                const Elf64_Shdr *sh = (const Elf64_Shdr *)(m + eh->e_shoff);
                for (int k = 0; k < eh->e_shnum && !found; k++) {
                    if (sh[k].sh_type != SHT_SYMTAB || sh[k].sh_link >= eh->e_shnum) continue;
                    const Elf64_Sym *sy = (const Elf64_Sym *)(m + sh[k].sh_offset);
                    const char *str = (const char *)(m + sh[sh[k].sh_link].sh_offset);
                    size_t n = sh[k].sh_size / sizeof(Elf64_Sym);
                    /* the load address: where mim_rt_init is against its symbol */
                    uintptr_t bias = 0;
                    for (size_t j = 0; j < n; j++)
                        if (strcmp(str + sy[j].st_name, "mim_rt_init") == 0) {
                            bias = (uintptr_t)&mim_rt_init - (uintptr_t)sy[j].st_value;
                            break;
                        }
                    uintptr_t at = pc - bias, best = 0;
                    const char *bn = NULL;
                    for (size_t j = 0; j < n; j++) {
                        if (ELF64_ST_TYPE(sy[j].st_info) != STT_FUNC || sy[j].st_value == 0) continue;
                        uintptr_t v = (uintptr_t)sy[j].st_value;
                        if (v <= at && v >= best && (sy[j].st_size == 0 || at < v + sy[j].st_size)) {
                            best = v;
                            bn = str + sy[j].st_name;
                        }
                    }
                    if (bn) {
                        snprintf(out, cap, "%s", bn);
                        found = out;
                    }
                }
                munmap((void *)m, (size_t)st.st_size);
            }
        }
    }
    close(fd);
    return found;
}
#endif
/* The function at `pc`, by its symbol (without the platform's `_`). */
MIM_CRASH_PART const char *crash_fn_name(uintptr_t pc, char *out, size_t cap) {
#ifdef __linux__
    return crash_elf_name(pc, out, cap);
#else
    /* (macOS: dladdr reads the executable's symbol table, local names too) */
    Dl_info di, self;
    if (dladdr((void *)pc, &di) && dladdr((void *)&mim_rt_init, &self) && di.dli_fbase == self.dli_fbase && di.dli_sname &&
        di.dli_saddr && (uintptr_t)di.dli_saddr <= pc) {
        snprintf(out, cap, "%s", di.dli_sname[0] == '_' && di.dli_sname[1] != '_' ? di.dli_sname + 1 : di.dli_sname);
        return out;
    }
    return NULL;
#endif
}

MIM_CRASH_FN static void crash_info(int sig, siginfo_t *si, void *ucv) {
    /* once: a fault while reporting one (or a second thread's) ends the
     * program as the signal would, with what was said so far */
    static int reporting = 0;
    if (__atomic_exchange_n(&reporting, 1, __ATOMIC_ACQ_REL)) {
        signal(sig, SIG_DFL);
        raise(sig);
        return;
    }
    alarm(2);
    fflush(stdout);
    ucontext_t *uc = (ucontext_t *)ucv;
    uintptr_t pc = 0, sp = 0;
#if defined(__APPLE__) && defined(__aarch64__)
    pc = uc->uc_mcontext->__ss.__pc;
    sp = uc->uc_mcontext->__ss.__sp;
#elif defined(__APPLE__) && defined(__x86_64__)
    pc = uc->uc_mcontext->__ss.__rip;
    sp = uc->uc_mcontext->__ss.__rsp;
#elif defined(__linux__) && defined(__x86_64__)
    pc = (uintptr_t)uc->uc_mcontext.gregs[16]; /* REG_RIP */
    sp = (uintptr_t)uc->uc_mcontext.gregs[15]; /* REG_RSP */
#elif defined(__linux__) && defined(__aarch64__)
    pc = uc->uc_mcontext.pc;
    sp = (uintptr_t)uc->uc_mcontext.sp;
#else
    (void)uc;
#endif
    uintptr_t addr = (uintptr_t)si->si_addr;
    /* a fault near the stack pointer (below it, or inside a big frame
     * that went past the stack's end): the stack ran out */
    uintptr_t dist = addr > sp ? addr - sp : sp - addr;
    int overflow = (sig == SIGSEGV || sig == SIGBUS) && sp && dist < ((uintptr_t)1 << 20);
    const char *what = overflow       ? "a stack overflow (a recursion too deep?)"
                     : sig == SIGSEGV ? "a bad memory access (SIGSEGV)"
                     : sig == SIGBUS  ? "a bad memory access (SIGBUS)"
                     : sig == SIGILL  ? "an illegal instruction (SIGILL)"
                                      : "an arithmetic fault (SIGFPE)";
    /* what happened first, then where, if it can be found: the report is
     * never lost to a failure while looking */
    char msg[256];
    if (!overflow && (sig == SIGSEGV || sig == SIGBUS))
        snprintf(msg, sizeof msg, "mimic: the program crashed: %s at address 0x%lx", what, (unsigned long)addr);
    else
        snprintf(msg, sizeof msg, "mimic: the program crashed: %s", what);
    ssize_t w = write(2, msg, strlen(msg));
    char sym[256], where[512];
    if (pc && crash_fn_name(pc, sym, sizeof sym)) {
        crash_where(sym, where, sizeof where);
        w = write(2, where, strlen(where));
    }
    w = write(2, "\n", 1);
    (void)w;
    signal(sig, SIG_DFL);
    raise(sig);
}
#else
static void crash_signal(int sig) {
    alarm(2);
    fflush(stdout);
    const char *m = sig == SIGSEGV ? "mimic: the program crashed: SIGSEGV (a bad memory access, or the stack ran out)\n"
                  : sig == SIGBUS  ? "mimic: the program crashed: SIGBUS (a bad memory access)\n"
                  : sig == SIGILL  ? "mimic: the program crashed: SIGILL (an illegal instruction)\n"
                                   : "mimic: the program crashed: SIGFPE (an arithmetic fault)\n";
    ssize_t w = write(2, m, strlen(m));
    (void)w;
    signal(sig, SIG_DFL);
    raise(sig);
}
#endif
#if defined(__APPLE__)
#include <TargetConditionals.h>
#endif
static void mim_crash_handlers(void) {
    /* (on a stack of its own: a stack overflow is reported too; tvOS and
     * watchOS have no sigaltstack) */
#if !(defined(__APPLE__) && (TARGET_OS_TV || TARGET_OS_WATCH))
    static char *alt;
    if (!alt && (alt = (char *)malloc(64 * 1024))) {
        stack_t ss;
        memset(&ss, 0, sizeof ss);
        ss.ss_sp = alt;
        ss.ss_size = 64 * 1024;
        sigaltstack(&ss, NULL);
    }
#endif
    struct sigaction sa;
    memset(&sa, 0, sizeof sa);
#if MIM_CRASH_NAMES
    sa.sa_sigaction = crash_info;
    /* (SA_NODEFER: a fault while reporting comes back to the handler,
     * which ends the program with what it said so far) */
    sa.sa_flags = SA_ONSTACK | SA_SIGINFO | SA_NODEFER;
#else
    sa.sa_handler = crash_signal;
    sa.sa_flags = SA_ONSTACK;
#endif
    sigemptyset(&sa.sa_mask);
    sigaction(SIGSEGV, &sa, NULL);
    sigaction(SIGBUS, &sa, NULL);
    sigaction(SIGILL, &sa, NULL);
    sigaction(SIGFPE, &sa, NULL);
}
#else
static void mim_crash_handlers(void) {}
#endif

/* ==== a list shrunk in place ==============================================
 * `xs ↑ k` and `xs ↓ k` of a list the compiled code owns at its last use:
 * held once, it keeps its block and loses its ends (a heap's pop, h ↑ (n -
 * 1), copied the heap every time). Only while its pool stays the same (or it
 * stays past the pools): free_block picks the pool by length. Else, and when
 * it is shared, as ↑ / ↓ always did, the list released. */
mim_val *mim_shrink_own(mim_val *xs, int64_t k, int32_t drop) {
    if (xs && xs->rank == 1 && xs->dtype != MIM_MAP && xs->dtype != MIM_OBJ && xs->dtype != MIM_FN &&
        __atomic_load_n(&xs->rc, __ATOMIC_ACQUIRE) == 1) {
        int64_t len = xs->len, n = count_size(k);
        if (n > len) n = len;
        int64_t keep = drop ? len - n : n;
        /* the first element kept */
        int64_t from = (!drop && k < 0) || (drop && k >= 0) ? len - keep : 0;
        int dt = xs->dtype;
        int c_old = class_of(dt, payload_bytes(dt, len)), c_new = class_of(dt, payload_bytes(dt, keep));
        /* (a pooled block into a smaller pool: the block is bigger than
         * that pool's, which is no harm there; a stack popped back and
         * forth over a pool's edge was copied at each pop) */
        if (c_old == c_new || (c_old >= SIZE_CLASSES && c_new >= SIZE_CLASSES) || c_old < SIZE_CLASSES) {
            size_t es = elsize(dt);
            if (IS_HANDLES(xs)) {
                mim_val **h = (mim_val **)xs->data;
                for (int64_t i = 0; i < from; i++) mim_release(h[i]);
                for (int64_t i = from + keep; i < len; i++) mim_release(h[i]);
            }
            if (from) memmove(xs->data, (char *)xs->data + from * es, (size_t)keep * es);
            /* a pooled block into a smaller pool's length: its own pool's
             * room recorded, so it goes back there when freed (the compiled
             * code's release leaves a list with a room to the runtime) */
            if (c_new < c_old && c_old < SIZE_CLASSES && !xs->desc) xs->desc = (const mim_desc *)(uintptr_t)class_bytes[c_old];
            xs->len = keep;
            if (es == 1) ((char *)xs->data)[keep] = 0;
            return xs;
        }
    }
    mim_val *kv = mim_int(k);
    mim_val *r = mim_prim2(drop ? P_DROP : P_TAKE, xs, kv);
    mim_release(kv);
    mim_release(xs);
    return r;
}
/* `xs ↑ k` and `xs ↓ k` of a list the compiled code lends, the count a
 * plain integer: what mim_prim2 gives, with no box made for the count (a
 * merge sort's halves, `xs ↑ mid` and `xs ↓ mid`, made one per call). */
mim_val *mim_take_drop_i(mim_val *a, int64_t n, int32_t drop) {
    need(a, "primitive");
    if (a->rank == 0) mim_panic("take/drop expects a vector on the left");
    int64_t len = dim_of(a, 0), k = count_size(n);
    if (k > len) k = len;
    if (a->rank >= 2) {
        if (!drop) return n >= 0 ? slice_rows(a, 0, k) : slice_rows(a, len - k, k);
        return n >= 0 ? slice_rows(a, k, len - k) : slice_rows(a, 0, len - k);
    }
    if (!drop) return n >= 0 ? slice(a, 0, k) : slice(a, len - k, k);
    return n >= 0 ? slice(a, k, len - k) : slice(a, 0, len - k);
}
/* `f(chars(s), …)` where f only reads the list (codegen's chars views):
 * whether s is all ASCII, so that its i-th character is its i-th byte and
 * f can read s itself (s is text: the compiler checked its type) */
static mim_val *ascii1(unsigned char c);
static mim_val **g_ascii1;
int64_t mim_text_ascii(mim_val *s) {
    const unsigned char *a = (const unsigned char *)s->data;
    int64_t n = s->len, i = 0;
    uint64_t acc = 0;
    for (; i + 8 <= n; i += 8) {
        uint64_t w;
        memcpy(&w, a + i, 8);
        acc |= w;
    }
    for (; i < n; i++) acc |= a[i];
    return (acc & 0x8080808080808080ull) == 0;
}
/* the shared one-letter strings, every ASCII one made: what such a view's
 * `cs[i]` reads (byte i of the text, an index into this table) */
static int g_ascii_full;
mim_val **mim_ascii_table(void) {
    if (!__atomic_load_n(&g_ascii_full, __ATOMIC_ACQUIRE)) {
        for (int c = 0; c < 128; c++) ascii1((unsigned char)c);
        __atomic_store_n(&g_ascii_full, 1, __ATOMIC_RELEASE);
    }
    return __atomic_load_n(&g_ascii1, __ATOMIC_ACQUIRE);
}
/* `cs[i]` of such a view out of bounds: the list's own error */
void mim_text_index_fail(mim_val *s, int64_t i, const char *at) {
    if (at) mim_at_fail(at);
    char buf[128];
    snprintf(buf, sizeof buf, "index %lld out of bounds for length %lld", (long long)i, (long long)s->len);
    mim_panic(buf);
}
/* ==== a float's bits, and floats as bytes ================================
 * (math::to_bits and the rest, bytes::of_f64s and bytes::to_f64s: weights
 * saved exactly, as 8 bytes each, little-endian on every target) */

static int64_t bits_int_arg(mim_val *x, const char *fn) {
    if (!x || x->rank != 0 || IS_FLOAT(x->dtype) || x->dtype == MIM_BOOL || IS_HANDLES(x)) {
        char buf[96];
        snprintf(buf, sizeof buf, "%s: expected an integer", fn);
        mim_panic(buf);
    }
    return geti(x, 0);
}

mim_val *mim_std_math_to_bits(mim_val *a) {
    double x = math_arg(a, "to_bits");
    uint64_t u;
    memcpy(&u, &x, 8);
    return mim_int((int64_t)u);
}

mim_val *mim_std_math_from_bits(mim_val *b) {
    uint64_t u = (uint64_t)bits_int_arg(b, "math::from_bits");
    double x;
    memcpy(&x, &u, 8);
    return mim_float(x);
}

mim_val *mim_std_math_to_bits32(mim_val *a) {
    float x = (float)math_arg(a, "to_bits32");
    uint32_t u;
    memcpy(&u, &x, 4);
    return mim_int((int64_t)u);
}

mim_val *mim_std_math_from_bits32(mim_val *b) {
    int64_t i = bits_int_arg(b, "math::from_bits32");
    if (i < 0 || i > 0xFFFFFFFFLL) mim_panic("math::from_bits32: the bits of an f32 are 0 … 4294967295");
    uint32_t u = (uint32_t)i;
    float x;
    memcpy(&x, &u, 4);
    return mim_float32(x);
}

mim_val *mim_std_bytes_of_f64s(mim_val *xs) {
    need(xs, "bytes::of_f64s");
    if (xs->rank != 1 || IS_HANDLES(xs) || (xs->len > 0 && !IS_FLOAT(xs->dtype) && xs->dtype != MIM_I64))
        mim_panic("bytes::of_f64s: expected a list of floats");
    mim_val *r = alloc(MIM_U8, 1, xs->len * 8);
    uint8_t *o = (uint8_t *)r->data;
    for (int64_t i = 0; i < xs->len; i++) {
        double x = getf(xs, i);
        uint64_t u;
        memcpy(&u, &x, 8);
        for (int k = 0; k < 8; k++) o[i * 8 + k] = (uint8_t)(u >> (8 * k));
    }
    return r;
}

mim_val *mim_std_bytes_to_f64s(mim_val *b) {
    need(b, "bytes::to_f64s");
    if (b->rank != 1 || (b->len > 0 && b->dtype != MIM_U8)) mim_panic("bytes::to_f64s: expected bytes ([u8])");
    if (b->len % 8) {
        char buf[128];
        snprintf(buf, sizeof buf, "bytes::to_f64s: %lld bytes is not a whole number of floats (8 bytes each)", (long long)b->len);
        mim_panic(buf);
    }
    mim_val *r = alloc(MIM_F64, 1, b->len / 8);
    const uint8_t *d = (const uint8_t *)b->data;
    for (int64_t i = 0; i < b->len / 8; i++) {
        uint64_t u = 0;
        for (int k = 0; k < 8; k++) u |= (uint64_t)d[i * 8 + k] << (8 * k);
        double x;
        memcpy(&x, &u, 8);
        ((double *)r->data)[i] = x;
    }
    return r;
}

/* An f64 as text: the shortest that reads back as the same number (15
 * significant digits where those do, as before; 16 or 17 where they do not:
 * "{x}" then parses back to x, as in Rust, Go, JavaScript and Python) */
static void fmt_f64(char *buf, size_t n, double x) {
    /* NaN is `nan` whatever its sign bit and payload, and the infinities
     * `inf` and `-inf`, on every C library (glibc prints `-nan`, Windows
     * `-nan(ind)`) */
    if (isnan(x) || isinf(x)) {
        snprintf(buf, n, "%s", isnan(x) ? "nan" : x > 0 ? "inf" : "-inf");
        return;
    }
    for (int prec = 15; prec <= 17; prec++) {
        snprintf(buf, n, "%.*g", prec, x);
        if (!isfinite(x) || strtod(buf, NULL) == x) return;
    }
}

/* ==== the memory check (debug builds) =====================================
 * free_block hands each freed value to memcheck_hold: its header is marked
 * (count MIM_FREED_RC; type MIM_FREED_DT, so no check of a type in compiled
 * code passes and every use reaches the runtime; length 0), its elements
 * filled with 0xDB, and it is kept in a queue (up to MC_KEEP values and
 * MC_BYTES bytes) before its memory goes back to be used again. A retain, a
 * release or a read of a marked value calls mim_memcheck_failed, which names
 * what was done and what the value was; `mimic lldb` stops there, with the
 * program's own stack above it. (A list freed before its last read went
 * unseen while its memory stayed as it was.) */
#ifdef MIM_MEMCHECK
#define MC_KEEP 65536
#define MC_BYTES ((size_t)64 << 20)
#define MC_BIG ((size_t)16 << 20)
typedef struct {
    mim_val *v;
    size_t bytes;
    int32_t dtype, rank;
    int64_t len;
    const mim_desc *desc;
} mc_entry;
static mc_entry *g_mc;
static int64_t g_mc_head, g_mc_n;
static size_t g_mc_bytes;
static int g_mc_lock;

static void mc_lock(void) {
    while (__atomic_test_and_set(&g_mc_lock, __ATOMIC_ACQUIRE)) {
    }
}
static void mc_unlock(void) { __atomic_clear(&g_mc_lock, __ATOMIC_RELEASE); }

/* (not static, never inlined: `mimic lldb` sets a breakpoint here) */
__attribute__((noinline)) void mim_memcheck_failed(const char *msg) {
    fflush(stdout);
    fprintf(stderr, "mimic panic: memory check: %s\n", msg);
    fprintf(stderr, "  (a debug build's check; `mimic lldb` stops at the place, with the stack)\n");
    exit(101);
}

static void memcheck_hit(const mim_val *v, const char *what) {
    mim_val was = {1, MIM_I64, 0, 0, NULL};
    int found = 0;
    mc_lock();
    for (int64_t k = 0; k < g_mc_n && !found; k++) {
        mc_entry *e = &g_mc[(g_mc_head + k) % MC_KEEP];
        if (e->v == v) {
            was.dtype = e->dtype;
            was.rank = e->rank;
            was.len = e->len;
            was.desc = e->dtype == MIM_OBJ ? e->desc : NULL;
            found = 1;
        }
    }
    mc_unlock();
    char buf[256];
    if (!found) snprintf(buf, sizeof buf, "a value was %s after it was freed", what);
    else if (was.rank == 0 && was.dtype != MIM_OBJ) snprintf(buf, sizeof buf, "a value (%s) was %s after it was freed", dtname(&was), what);
    else snprintf(buf, sizeof buf, "a value (%s, %lld element%s) was %s after it was freed", dtname(&was), (long long)was.len, was.len == 1 ? "" : "s", what);
    mim_memcheck_failed(buf);
}

static mim_val *memcheck_hold(mim_val *v, size_t bytes, size_t *out_bytes, int *out_dt) {
    mc_entry e = {v, bytes, v->dtype, v->rank, v->len, v->desc};
    /* (the block that goes back is freed by its own size and type: texts
     * keep classes of their own, class_of) */
    *out_dt = v->dtype;
    size_t size = sizeof(mim_val) + bytes;
    memset(v->data, 0xDB, bytes < MC_BIG ? bytes : MC_BIG);
    v->rc = MIM_FREED_RC;
    v->dtype = MIM_FREED_DT;
    v->rank = 1;
    v->len = 0;
    if (size > MC_BIG) {
        /* (a very large block is not kept: its memory goes back at once) */
        *out_bytes = bytes;
        return v;
    }
    mc_entry out = {0};
    mc_lock();
    if (!g_mc) g_mc = (mc_entry *)calloc(MC_KEEP, sizeof(mc_entry));
    if (!g_mc) {
        mc_unlock();
        *out_bytes = bytes;
        return v;
    }
    if (g_mc_n == MC_KEEP || g_mc_bytes + size > MC_BYTES) {
        out = g_mc[g_mc_head];
        g_mc_head = (g_mc_head + 1) % MC_KEEP;
        g_mc_n--;
        g_mc_bytes -= sizeof(mim_val) + out.bytes;
    }
    g_mc[(g_mc_head + g_mc_n) % MC_KEEP] = e;
    g_mc_n++;
    g_mc_bytes += size;
    mc_unlock();
    *out_bytes = out.bytes;
    *out_dt = out.dtype;
    return out.v;
}
#endif
/* ==== one-character ASCII strings, made once ==============================
 * `chars(s)` and `char_of(c)` gave a new string for every character (a
 * Caesar cipher over 10 MB made 20 million and freed them again); the 128
 * ASCII ones are made once, never freed, and shared. */
/* (the table allocated at first use: a static one would move the globals
 * after it, which once measured as a slowdown elsewhere) */
static mim_val **g_ascii1;

static mim_val *ascii1(unsigned char c) {
    mim_val **t = __atomic_load_n(&g_ascii1, __ATOMIC_ACQUIRE);
    if (!t) {
        mim_val **n = (mim_val **)calloc(128, sizeof(mim_val *));
        if (!n) {
            char b = (char)c;
            return mim_str(&b, 1);
        }
        mim_val **expected = NULL;
        if (__atomic_compare_exchange_n(&g_ascii1, &expected, n, 0, __ATOMIC_ACQ_REL, __ATOMIC_ACQUIRE)) t = n;
        else {
            free(n);
            t = expected;
        }
    }
    mim_val *v = __atomic_load_n(&t[c], __ATOMIC_ACQUIRE);
    if (v) return v;
    char b = (char)c;
    mim_val *n = immortal(mim_str(&b, 1));
    mim_val *expected = NULL;
    if (__atomic_compare_exchange_n(&t[c], &expected, n, 0, __ATOMIC_ACQ_REL, __ATOMIC_ACQUIRE)) return n;
    return expected; /* another thread made it first (this one stays, immortal, unused) */
}

/* `e else { … }` (the parser writes calls to these): whether an Option or
 * Result holds a value (Some, Ok), and that value (owned). */
mim_val *mim_std___has_value(mim_val *o) { return mim_bool(mim_unwrap_ok(o)); }
mim_val *mim_std___value_of(mim_val *o) { return mim_obj_get(o, 0); }

/* `m[i] = row` (and `m[i, j] = …` with fewer indices than dimensions): the
 * `cell` elements from `off` replaced by those of a list that long, or all
 * set to a number; copy-on-write as for one element, a byte matrix keeping
 * bytes (0 … 255). */
void mim_set_cell(mim_val **slot, int64_t off, int64_t cell, mim_val *v) {
    mim_val *xs = *slot;
    need(v, "indexed assignment");
    if (IS_HANDLES(xs) || IS_HANDLES(v)) mim_panic("indexed assignment of a row: a matrix of numbers takes a list of numbers");
    int whole = v->rank != 0;
    if (whole && (v->rank != 1 || v->len != cell)) {
        char buf[200];
        if (v->rank == 1)
            snprintf(buf, sizeof buf, "indexed assignment of a row: the row has %lld elements, the list given %lld", (long long)cell, (long long)v->len);
        else
            snprintf(buf, sizeof buf, "indexed assignment of a row: the row has %lld elements; give a list that long, or one number", (long long)cell);
        mim_panic(buf);
    }
    int newdt = xs->dtype;
    if (IS_FLOAT(v->dtype) && !IS_FLOAT(xs->dtype) && xs->dtype != MIM_U8) newdt = MIM_F64;
    if (xs->dtype == MIM_U8 && IS_FLOAT(v->dtype)) mim_panic("indexed assignment: a byte is an integer from 0 to 255");
    if (__atomic_load_n(&xs->rc, __ATOMIC_ACQUIRE) > 1 || newdt != xs->dtype) {
        mim_val *c = alloc_like(newdt, xs);
        for (int64_t j = 0; j < xs->len; j++) {
            if (IS_FLOAT(newdt)) setf(c, j, getf(xs, j));
            else seti(c, j, geti(xs, j));
        }
        mim_release(xs);
        *slot = xs = c;
    }
    for (int64_t j = 0; j < cell; j++) {
        int64_t from = whole ? j : 0;
        if (xs->dtype == MIM_U8) {
            int64_t b = geti(v, from);
            if (b < 0 || b > 255) mim_panic("indexed assignment: a byte is an integer from 0 to 255");
            ((uint8_t *)xs->data)[off + j] = (uint8_t)b;
        } else if (IS_FLOAT(xs->dtype)) {
            setf(xs, off + j, getf(v, from));
        } else {
            seti(xs, off + j, geti(v, from));
        }
    }
}
/* Linux: the main thread's stack grows as it is used, up to the soft stack
 * limit (8 MB by default). Raised to 512 MB (or the hard limit, if lower):
 * deep recursion the net cannot take over (a function giving back a list)
 * then runs as far as on macOS and Windows, whose executables ask for a
 * 512 MB stack when linked. Elsewhere: nothing. */
#if defined(__linux__) && !defined(__wasi__)
#include <sys/resource.h>
static void mim_grow_stack(void) {
    struct rlimit r;
    const rlim_t want = (rlim_t)512 << 20;
    if (getrlimit(RLIMIT_STACK, &r) != 0 || r.rlim_cur == RLIM_INFINITY || r.rlim_cur >= want) return;
    r.rlim_cur = (r.rlim_max == RLIM_INFINITY || r.rlim_max >= want) ? want : r.rlim_max;
    setrlimit(RLIMIT_STACK, &r);
}
#else
static void mim_grow_stack(void) {}
#endif

/* ⍳ k ¨ (b => +/ (xs == b)): how many times each of 0 … k - 1 is in xs,
 * in one pass over xs, where the map made k passes (huffman's 256 byte
 * counts over 256 KiB: 67 million comparisons for 262,144 elements).
 * A list of other numbers: each count as the map makes it. */
mim_val *mim_count_values(mim_val *xs, int64_t k) {
    if (k < 0) mim_panic("⍳ (iota) of a negative number");
    if (!xs || xs->rank != 1 || (xs->dtype != MIM_I64 && xs->dtype != MIM_U8 && xs->dtype != MIM_I32)) {
        mim_val *r = alloc(MIM_I64, 1, k);
        for (int64_t b = 0; b < k; b++) {
            mim_val *bv = mim_int(b), *eq = mim_binop(OP_EQ, xs, bv), *s = mim_prim1(P_SUM, eq);
            ((int64_t *)r->data)[b] = mim_as_i64(s);
            mim_release(bv);
            mim_release(eq);
            mim_release(s);
        }
        return r;
    }
    mim_val *r = alloc(MIM_I64, 1, k);
    int64_t *c = (int64_t *)r->data, n = xs->len;
    memset(c, 0, sizeof(int64_t) * (size_t)k);
    if (xs->dtype == MIM_U8) {
        const uint8_t *d = (const uint8_t *)xs->data;
        if (k >= 256) {
            for (int64_t i = 0; i < n; i++) c[d[i]]++;
        } else {
            for (int64_t i = 0; i < n; i++)
                if (d[i] < k) c[d[i]]++;
        }
    } else if (xs->dtype == MIM_I32) {
        const int32_t *d = (const int32_t *)xs->data;
        for (int64_t i = 0; i < n; i++)
            if ((uint64_t)(int64_t)d[i] < (uint64_t)k) c[d[i]]++;
    } else {
        const int64_t *d = (const int64_t *)xs->data;
        for (int64_t i = 0; i < n; i++)
            if ((uint64_t)d[i] < (uint64_t)k) c[d[i]]++;
    }
    return r;
}

/* elementwise operations on matrices fused in one loop (fuse.rs
 * fused_matrix), each matrix read as it is or transposed (`t`): b (as
 * read) of a's shape (as read), else the stop the runtime's operator gives
 * (it transposed first, then compared) */
static void read_dims(const mim_val *m, int64_t t, int64_t d[2]) {
    d[0] = SHAPE(m)[t ? 1 : 0];
    d[1] = SHAPE(m)[t ? 0 : 1];
}

void mim_same_shape2(mim_val *a, int64_t ta, mim_val *b, int64_t tb) {
    int64_t da[2], db[2];
    read_dims(a, ta, da);
    read_dims(b, tb, db);
    if (da[0] == db[0] && da[1] == db[1]) return;
    char buf[200];
    snprintf(buf, sizeof buf, "shape mismatch: [%lld %lld] vs [%lld %lld]", (long long)da[0], (long long)da[1], (long long)db[0], (long long)db[1]);
    mim_panic(buf);
}

/* r (a fresh list of like's elements' count) given like's shape, as read */
mim_val *mim_shape_like(mim_val *r, mim_val *like, int64_t t) {
    if (like->rank == 2 && r->rank == 1 && r->len == like->len) {
        int64_t d[2];
        read_dims(like, t, d);
        set_shape(r, 2, d);
    }
    return r;
}

/* a ⥊ dims, a owned (a list or array the compiled code made or holds for the
 * last time): held once and of as many elements as the shape, the same
 * storage given the new shape, nothing copied (`⍳ (n × d) ¨ f ⥊ [n d]` made
 * the list, then copied it whole into the matrix); else reshape's copy, a
 * released */
mim_val *mim_take_reshape(mim_val *a, mim_val *b) {
    if (a && b && a != b && a->rank >= 1 && a->dtype != MIM_OBJ && a->dtype != MIM_MAP && a->dtype != MIM_FN && !IS_FLOAT(b->dtype) && !IS_HANDLES(b) && b->rank <= 1 &&
        __atomic_load_n(&a->rc, __ATOMIC_ACQUIRE) == 1) {
        int R = b->rank == 0 ? 1 : (int)b->len;
        if (R >= 1 && R <= 16) {
            int64_t dims[16], n = 1;
            int ok = 1;
            for (int k = 0; k < R; k++) {
                dims[k] = geti(b, b->rank == 0 ? 0 : k);
                if (dims[k] < 0) ok = 0;
                n *= dims[k];
            }
            if (ok && n == a->len && n > 0) {
                if (a->rank >= 2) {
                    free((void *)a->desc);
                    a->desc = NULL;
                }
                if (R >= 2) {
                    set_shape(a, R, dims);
                } else {
                    a->rank = 1;
                }
                return a;
            }
        }
    }
    mim_val *r = reshape(a, b);
    mim_release(a);
    return r;
}

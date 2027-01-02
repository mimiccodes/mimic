/* Mimic runtime — array layer. See mimic_rt.h for the ownership contract.
 *
 * Milestone 2 (phase 1): refcounts are atomic and bulk kernels run on a
 * thread pool. Work is split into fixed-size chunks (independent of the
 * thread count), so results — including floating-point reductions — are
 * bit-identical for any number of threads.
 *
 * Tuning (environment):
 *   MIMIC_THREADS     worker count (default: online CPUs; 1 = sequential)
 *   MIMIC_PAR_GRAIN   elements per chunk (default 16384)
 *   MIMIC_NO_EACH_LOOP  `¨` over waiting functions uses the cores, not a
 *                       task per element on the event loop (for debugging)
 */
#include <math.h>
#include <stddef.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <errno.h>
#include <string.h>
#include <time.h>

#if defined(__wasi__) || defined(MIMIC_NO_THREADS)
#define MIM_THREADS 0
#elif defined(_WIN32)
#define MIM_THREADS 1
#include <winsock2.h> /* before windows.h, which would bring the old winsock.h */
#include <ws2tcpip.h>
#include <windows.h>
#include <bcrypt.h>
/* what the C library on Windows lacks */
#define gmtime_r(t, tm) (gmtime_s((tm), (t)) == 0 ? (tm) : NULL)
#define localtime_r(t, tm) (localtime_s((tm), (t)) == 0 ? (tm) : NULL)
static void *memmem(const void *h, size_t hn, const void *n, size_t nn) {
    if (nn == 0) return (void *)h;
    for (const char *p = (const char *)h; hn >= nn; p++, hn--)
        if (*p == *(const char *)n && memcmp(p, n, nn) == 0) return (void *)p;
    return NULL;
}
#include <pthread.h> /* winpthreads (mingw-w64): futures, the net reducer */
/* the monotonic clock from Windows itself: MinGW's clock_gettime lives in
 * winpthreads, and the thread pool's timing brought that whole library
 * (15 KB) into every executable; the wall clock (CLOCK_REALTIME) as before */
static int mim_clock_mono(struct timespec *ts) {
    static LARGE_INTEGER f;
    LARGE_INTEGER c;
    if (!f.QuadPart) QueryPerformanceFrequency(&f);
    QueryPerformanceCounter(&c);
    ts->tv_sec = (time_t)(c.QuadPart / f.QuadPart);
    ts->tv_nsec = (long)((c.QuadPart % f.QuadPart) * 1000000000LL / f.QuadPart);
    return 0;
}
#define clock_gettime(c, ts) ((c) == CLOCK_MONOTONIC ? mim_clock_mono(ts) : (clock_gettime)((c), (ts)))
#include <unistd.h>
#else
#define MIM_THREADS 1
#include <pthread.h>
#include <sched.h>
#include <unistd.h>
#if defined(__GLIBC__)
/* an older glibc (2.28, which the Linux release is built against)
 * declares memmem only with _GNU_SOURCE, which would change other
 * functions of the runtime: the runtime then failed to compile */
extern void *memmem(const void *, size_t, const void *, size_t);
#endif
#endif

/* Platform BLAS, looked up at run time (no link-time dependency): Apple's
 * Accelerate everywhere on Apple systems, OpenBLAS when installed on Linux. */
#if !defined(_WIN32) && !defined(__wasi__)
#include <sys/mman.h>
#endif

#if (defined(__APPLE__) || defined(__linux__)) && !defined(__wasi__)
#define MIM_DLBLAS 1
#include <dlfcn.h>
#endif

/* BOXED: a vector of handles (nested arrays, lists of strings/records).
 * OBJ: a record or union variant — `len` field handles plus a descriptor. */
typedef enum { MIM_I64 = 0, MIM_F64 = 1, MIM_BOOL = 2, MIM_CHAR = 3, MIM_BOXED = 4, MIM_OBJ = 5, MIM_FN = 6, MIM_MAP = 7, MIM_U8 = 8, MIM_F32 = 9, MIM_I32 = 10, MIM_C128 = 11, MIM_C64 = 12, MIM_I8 = 13, MIM_I16 = 14, MIM_U16 = 15, MIM_U32 = 16, MIM_U64 = 17, MIM_RECS = 18 } mim_dtype;
/* MIM_RECS: a list of records stored flat, their fields one after another
 * (each as a record's field: a raw number or a handle), `len` the number
 * of fields in all, `desc` the records' descriptor. Made and read only by
 * the compiled code's fused loops (and released): anything else is handed
 * a list of records made from it (mim_recs_box). */
/* complex numbers: two f64 (c128) or two f32 (c64), the real part first,
 * flat in a list as in C's `double _Complex` arrays */
#define IS_CPLX(dt) ((dt) == MIM_C128 || (dt) == MIM_C64)
/* floats of either width (f32 arithmetic is computed in double and rounded
 * to f32 after every operation: exactly f32 arithmetic for + - × ÷) */
#define IS_FLOAT(dt) ((dt) == MIM_F64 || (dt) == MIM_F32)
/* plain numbers (and truth values): i64, f64, bool, f32, i32, u8 */
#define IS_NUMDT(dt) ((dt) == MIM_I64 || (dt) == MIM_F64 || (dt) == MIM_BOOL || (dt) == MIM_F32 || (dt) == MIM_I32 || (dt) == MIM_U8 || IS_NEWINT(dt))
/* the sized integers added in 0.4.7: i8, i16, u16, u32, u64 */
#define IS_NEWINT(dt) ((dt) >= MIM_I8 && (dt) <= MIM_U64)
/* integers whose arithmetic wraps at their own width (i32 and the sized
 * ones; u8 is the byte, whose arithmetic is an i64's) */
#define IS_SIZED(dt) ((dt) == MIM_I32 || IS_NEWINT(dt))
/* any whole number stored as such */
#define IS_INTDT(dt) ((dt) == MIM_I64 || (dt) == MIM_U8 || IS_SIZED(dt))
static inline int dt_bits(int dt) {
    switch (dt) {
    case MIM_I8: case MIM_U8: case MIM_BOOL: case MIM_CHAR: return 8;
    case MIM_I16: case MIM_U16: return 16;
    case MIM_I32: case MIM_U32: return 32;
    default: return 64;
    }
}
static inline int dt_unsigned(int dt) { return dt == MIM_U8 || dt == MIM_U16 || dt == MIM_U32 || dt == MIM_U64; }
/* x as a value of the integer dtype dt (two's complement, wrapping) */
static inline int64_t wrap_dt(int dt, int64_t x) {
    switch (dt) {
    case MIM_I8: return (int8_t)(uint8_t)x;
    case MIM_U8: return (uint8_t)x;
    case MIM_I16: return (int16_t)(uint16_t)x;
    case MIM_U16: return (uint16_t)x;
    case MIM_I32: return (int32_t)(uint32_t)x;
    case MIM_U32: return (uint32_t)x;
    default: return x;
    }
}
/* whether the i64 x is a value of the integer dtype dt (a u64 holds every
 * value of 0 or more) */
static inline int fits_dt(int dt, int64_t x) { return dt == MIM_U64 ? x >= 0 : wrap_dt(dt, x) == x; }

/* Emitted by the compiler, one per record type / union variant. */
typedef struct {
    const char *type_name;
    const char *variant; /* NULL for records */
    int32_t tag;         /* variant index */
    int32_t nfields;
    const char *const *fields; /* record field names (NULL for variants) */
    /* fields stored as raw 8-byte numbers instead of handles (bit i: field
     * i): i64, f64 (fbits) or bool (bbits, 0/1); both fbits and bbits: a
     * u64 (the other sized whole numbers are stored as i64s); the program's
     * own types */
    uint64_t raw, fbits, bbits;
} mim_desc;
#define MIM_SLOT_U64(d, i) (((((d)->fbits & (d)->bbits) >> (i)) & 1) != 0)

/* The standard library's type descriptors, defined by each compiled program.
 * On Windows they are weak: a program that never uses one (a raw `.mnet`)
 * links without it, as unused code is dropped before linking elsewhere. */
#ifdef _WIN32
#define MIM_STD_DESC extern const mim_desc __attribute__((weak))
#else
#define MIM_STD_DESC extern const mim_desc
#endif

/* FN: a function value — `len` captured handles plus a descriptor (stored in
 * `desc`); `code(env, args)` borrows both and returns an owned value. */
typedef struct mim_val mim_val;
typedef mim_val *(*mim_code)(mim_val *const *env, mim_val *const *args);
typedef struct {
    const char *name;
    mim_code code;
    int32_t arity;
    int32_t pure; /* 0 effects in order, 1 pure, 2 effects that may overlap */
} mim_fn_desc;

typedef struct mim_val {
    int64_t rc; /* atomic; >= MIM_IMMORTAL means never freed */
    int32_t dtype;
    int32_t rank;
    int64_t len;
    const mim_desc *desc; /* MIM_OBJ only */
    /* the elements, right after the header (one allocation per value) */
    _Alignas(8) unsigned char data[];
} mim_val;

#define IS_HANDLES(v) ((v)->dtype == MIM_BOXED || (v)->dtype == MIM_OBJ || (v)->dtype == MIM_FN || (v)->dtype == MIM_MAP)
#define FN_DESC(v) ((const mim_fn_desc *)(const void *)(v)->desc)

#define MIM_IMMORTAL ((int64_t)1 << 62)

/* Debug builds' memory check (-DMIM_MEMCHECK=1, mimic_own.c): a freed value
 * is marked (its count MIM_FREED_RC, its type MIM_FREED_DT, so the compiled
 * code's checks of a type never pass and it reaches the runtime), filled with
 * junk, and kept a while before its memory is used again; a retain, a release
 * or a read of it stops the program. Release builds: nothing. */
#ifdef MIM_MEMCHECK
#define MIM_FREED_RC ((int64_t)-0x5EED0DEAD)
#define MIM_FREED_DT 0x7EED
static void memcheck_hit(const mim_val *v, const char *what);
static mim_val *memcheck_hold(mim_val *v, size_t bytes, size_t *out_bytes, int *out_dt);
#define MEMCHECK(v, what) do { if ((v) && (v)->rc == MIM_FREED_RC) memcheck_hit((v), (what)); } while (0)
#else
#define MEMCHECK(v, what) ((void)0)
#endif

typedef mim_val *(*mim_fn1)(mim_val *);

enum { OP_ADD, OP_SUB, OP_MUL, OP_DIV, OP_MOD, OP_EQ, OP_NE, OP_LT, OP_LE, OP_GT, OP_GE, OP_AND, OP_OR, OP_IDIV, OP_MAX2, OP_MIN2,
       OP_BAND, OP_BOR, OP_BXOR, OP_SHL, OP_SHR, OP_USHR };
#define IS_BITOP(op) ((op) >= OP_BAND && (op) <= OP_USHR)
/* shift amounts use their low 6 bits, as the hardware does */
#define SHL64(x, y) ((int64_t)((uint64_t)(x) << ((y) & 63)))
#define SHR64(x, y) ((x) >> ((y) & 63))
#define USHR64(x, y) ((int64_t)((uint64_t)(x) >> ((y) & 63)))
enum { UOP_NEG, UOP_NOT, UOP_ABS, UOP_BNOT };
enum { P_IOTA, P_SHAPE, P_REVERSE, P_SUM, P_PRODUCT, P_MAX, P_MIN, P_LEN, P_PRINT, P_TAKE, P_DROP, P_KEEP, P_EACH, P_RANGE,
       P_RESHAPE = 21, P_TRANSPOSE = 22, P_MATMUL = 23 };

void mim_panic(const char *msg);

/* floored modulo with a single division */
static inline int64_t floormod(int64_t x, int64_t y) {
    int64_t r = x % y;
    return (r != 0 && ((r ^ y) < 0)) ? r + y : r;
}

/* floored integer division (matches `%`): 7 div 2 = 3, -7 div 2 = -4 */
static int64_t floordiv(int64_t x, int64_t y) {
    if (y == 0) mim_panic("integer division by zero");
    int64_t q = x / y;
    if ((x % y != 0) && ((x < 0) != (y < 0))) q--;
    return q;
}
enum { TY_INT = 1, TY_FLOAT, TY_BOOL, TY_CHAR, TY_STR, TY_INTVEC, TY_FLOATVEC, TY_BOOLVEC, TY_FN, TY_BYTES, TY_F32, TY_I32, TY_F32VEC, TY_I32VEC, TY_COMPLEX, TY_COMPLEXVEC };
/* (the sized integers' codes: these plus their dtype; also in the compiler, type_code) */
enum { TY_SIZED = 64, TY_SIZEDVEC = 96 };

static void park_forever(void);
static void stop_in_order(void);

/* Where the failure on its way happened (`src/main.mim:4`): compiled code
 * calls mim_at_fail just before it reports a failure (in the cold block, so
 * the checks cost nothing more), release builds too. One per thread: a
 * parallel pass's chunks fail in their own places. */
#if MIM_THREADS
static _Thread_local const char *t_fail_at;
#else
static const char *t_fail_at;
#endif
/* (both go inside the compiled code's stubs of failures: no function of
 * their own in the program, which would change how its machine code is
 * split into parts, shim.cpp) */
__attribute__((always_inline)) void mim_at_fail(const char *at) { t_fail_at = at; }
__attribute__((always_inline)) void mim_panic_at(const char *msg, const char *at) {
    if (at) t_fail_at = at;
    mim_panic(msg);
}

void mim_panic(const char *msg) {
    /* in a parallel pass: the stop of the lowest chunk is the one reported */
    stop_in_order();
    /* Several worker threads may panic at once: only the first reports and
     * exits (exit() is not safe to call concurrently); the rest park. */
    static int panicking = 0;
    if (__atomic_exchange_n(&panicking, 1, __ATOMIC_ACQ_REL)) park_forever();
    fflush(stdout);
    if (t_fail_at)
        fprintf(stderr, "mimic panic: %s: %s\n", t_fail_at, msg);
    else
        fprintf(stderr, "mimic panic: %s\n", msg);
    exit(101);
}

/* The size of a count given to take or drop (`xs ↑ n`, `xs ↓ n`): its
 * absolute value. The smallest i64 has none (it was taken as itself, a
 * negative size, and the copy asked for more memory than there is). */
static int64_t count_size(int64_t n) {
    if (n == INT64_MIN) mim_panic("take/drop: a count of -9223372036854775808 (the smallest i64) has no size: its absolute value does not fit in an i64");
    return n < 0 ? -n : n;
}

/* ==== profiler (`mimic profile`) =========================================
 * With MIMIC_PROFILE=<file>, a sampler thread interrupts every registered
 * thread (the main thread, the pool's workers, task threads) about
 * MIMIC_PROFILE_HZ times a second (default 1000) and records where it is:
 * the program counter and the return addresses found by following the
 * frame pointers (profile builds keep them). A thread waiting for work
 * only counts a waiting sample. At exit the samples and the counters
 * (allocation, copies, GPU time) go to the file; `mimic profile` names the
 * functions and prints the report. Without the variable all of this is
 * off: a load and a branch in a few places. */
#if MIM_THREADS && !defined(__wasi__)
#define MIM_PROF 1
#ifndef _WIN32
#include <signal.h>
#ifdef __APPLE__
#include <sys/ucontext.h>
#else
#include <ucontext.h>
#endif
#endif
#endif

#define PROF_DEPTH 24
#define PROF_THREADS 512
typedef struct {
    uint16_t thread;
    uint8_t idle;
    uint8_t depth;
    uint32_t pad;
    uint64_t pc[PROF_DEPTH];
} prof_sample;

typedef struct {
#ifdef _WIN32
    HANDLE h;
#elif MIM_THREADS
    pthread_t th;
#endif
    uintptr_t hi;           /* the top of the stack: frame pointers stay below */
    volatile uintptr_t co_hi; /* while a coroutine runs here: the top of its stack */
    volatile int *idle;     /* the thread's t_prof_idle */
    int ready;              /* atomic: 1 while the thread can be sampled */
    int64_t waiting;        /* atomic: samples while it waited for work */
    int worker;             /* a pool worker: runs other threads' jobs */
    char name[24];
} prof_thread;

int32_t mim_prof_on = 0;
static prof_sample *g_prof;
static int64_t g_prof_cap, g_prof_n;
static prof_thread g_prof_threads[PROF_THREADS];
static int g_prof_nthreads;
static _Thread_local volatile int t_prof_idle;
static _Thread_local int t_prof_id = -1;
static int g_prof_stop;
static int64_t g_prof_t0, g_prof_hz = 1000, g_prof_rounds;
static const char *g_prof_path;
static int64_t g_prof_for_ns;
/* asked to stop: Ctrl-C while profiling, or the file MIMIC_PROFILE_STOP
 * names appeared (an editor's Stop button) */
static volatile int g_prof_quit;
static const char *g_prof_stop_path;
/* counters, while profiling */
int64_t mim_prof_gpu_ns, mim_prof_gpu_kernels, mim_prof_gpu_bytes, mim_prof_copy_bytes, mim_prof_copies;

static int64_t prof_now(void) {
#ifdef _WIN32
    LARGE_INTEGER f, c;
    QueryPerformanceFrequency(&f);
    QueryPerformanceCounter(&c);
    return (int64_t)((double)c.QuadPart * 1e9 / (double)f.QuadPart);
#else
    struct timespec ts;
    clock_gettime(CLOCK_MONOTONIC, &ts);
    return (int64_t)ts.tv_sec * 1000000000LL + ts.tv_nsec;
#endif
}

#define PROF_IDLE(on) \
    do { \
        if (mim_prof_on) t_prof_idle = (on); \
    } while (0)

/* the stack of the thread that started the pool's current job: a worker's
 * samples continue with it, so time in a parallel loop belongs to the
 * Mimic function that started the loop */
#define PROF_JOB_DEPTH 16
static uint64_t g_prof_job[PROF_JOB_DEPTH];
static int g_prof_job_depth;
static void prof_job(void);
static void prof_stack_top(uintptr_t top);
static void prof_register(const char *name);
static void prof_unregister(void);
static void prof_start(const char *path);
static void prof_dump(void);
void mim_rt_init(int32_t argc, char **argv);
void mim_big_pages(void *p, size_t n); /* (below: 2 MB pages for big blocks) */

/* ==== thread pool ======================================================== */

typedef void (*mim_task)(void *ctx, int64_t lo, int64_t hi);

static int64_t g_grain = 16384;
/* the same, for compiled kernels to read without a call */
int64_t mim_grain = 16384;
static int g_nthreads = 1;
/* g_nthreads for compiled code (a scan on one thread makes one pass) */
int64_t mim_threads = 1;
static _Thread_local int t_in_parallel = 0;
extern int32_t mim_fj_open;

static void conv_memo_clear(void); /* (declared for every build: the shutdown calls it, threads or not) */
#if MIM_THREADS
#ifdef _WIN32
typedef SRWLOCK mim_mutex;
typedef CONDITION_VARIABLE mim_cond;
#define mutex_init(m) InitializeSRWLock(m)
#define mutex_lock(m) AcquireSRWLockExclusive(m)
#define mutex_unlock(m) ReleaseSRWLockExclusive(m)
#define mutex_trylock(m) TryAcquireSRWLockExclusive(m)
#define cond_init(c) InitializeConditionVariable(c)
#define cond_wait(c, m) SleepConditionVariableSRW(c, m, INFINITE, 0)
#define cond_broadcast(c) WakeAllConditionVariable(c)
#define cond_signal(c) WakeConditionVariable(c)
#else
typedef pthread_mutex_t mim_mutex;
typedef pthread_cond_t mim_cond;
#define mutex_init(m) pthread_mutex_init(m, NULL)
#define mutex_lock(m) pthread_mutex_lock(m)
#define mutex_unlock(m) pthread_mutex_unlock(m)
#define mutex_trylock(m) (pthread_mutex_trylock(m) == 0)
#define cond_init(c) pthread_cond_init(c, NULL)
#define cond_wait(c, m) pthread_cond_wait(c, m)
#define cond_broadcast(c) pthread_cond_broadcast(c)
#define cond_signal(c) pthread_cond_signal(c)
#endif

/* One job at a time, published by the main thread. Workers that pick it up
 * register in `active`, so the job (on the caller's stack) outlives them. */
typedef struct {
    mim_task fn;
    void *ctx;
    int64_t n, nchunks, grain;
    int64_t next;      /* atomic: next chunk to claim */
    int64_t remaining; /* atomic: chunks not yet finished */
    int64_t active;    /* workers attached (guarded by g_mu) */
} mim_job;

/* The job and chunk this thread is running (job NULL outside a parallel
 * pass): plain stores, read only by a stop on this thread (stop_in_order) */
typedef struct {
    mim_job *job;
    int64_t chunk;
} run_slot;
static _Thread_local run_slot t_run;

static mim_mutex g_mu;
static mim_cond g_work, g_done;
static mim_job *g_job = NULL;
static uint64_t g_gen = 0;
static int g_started = 0;

static void run_chunks(mim_job *j, run_slot *slot) {
    slot->job = j;
    for (;;) {
        int64_t c = __atomic_fetch_add(&j->next, 1, __ATOMIC_RELAXED);
        if (c >= j->nchunks) break;
        int64_t lo = c * j->grain, hi = lo + j->grain;
        if (hi > j->n) hi = j->n;
        slot->chunk = c;
        j->fn(j->ctx, lo, hi);
        if (__atomic_sub_fetch(&j->remaining, 1, __ATOMIC_ACQ_REL) == 0) {
            mutex_lock(&g_mu);
            cond_broadcast(&g_done);
            mutex_unlock(&g_mu);
        }
    }
    slot->job = NULL;
}

/* A stop (a panic) inside a chunk of a parallel pass names what the
 * program met first in order, as on one core: an index out of bounds, a
 * value not a byte. Chunks run their elements in order and are claimed in
 * order, so the lowest chunk that stops has the first one, and every chunk
 * before it has been claimed. The chunk records itself, takes the chunks
 * nobody has claimed out of the pass (none of them starts), and waits for
 * the chunks claimed before it to finish (or stop too); the lowest then
 * reports, the others park. A pass that does not stop pays nothing for
 * this beyond plain stores of its job and chunk: all the bookkeeping is
 * here, and a stop always ends the program, so it is never reset. There
 * is no time limit: a chunk before it that never finishes would keep one
 * core from reaching the stop too, and the runtime holds no lock while it
 * stops. (Fork-join's chunks are its workers, not elements in order: a
 * stop there reports at once.) */
static int64_t g_stop_chunk = INT64_MAX; /* atomic: the lowest chunk stopped */
static int64_t g_stop_parked = 0;        /* atomic: chunks stopped, waiting here */
static void fj_worker(void *ctx, int64_t lo, int64_t hi);

static void stop_in_order(void) {
    mim_job *j = t_run.job;
    if (!j || j->fn == fj_worker) return;
    t_run.job = NULL; /* a stop while stopping reports at once */
    int64_t c = t_run.chunk;
    int64_t s = __atomic_load_n(&g_stop_chunk, __ATOMIC_ACQUIRE);
    while (c < s && !__atomic_compare_exchange_n(&g_stop_chunk, &s, c, 0, __ATOMIC_ACQ_REL, __ATOMIC_ACQUIRE)) {
    }
    __atomic_add_fetch(&g_stop_parked, 1, __ATOMIC_ACQ_REL);
    /* the chunks nobody has claimed: never started, no longer waited for */
    int64_t from = __atomic_exchange_n(&j->next, j->nchunks, __ATOMIC_ACQ_REL);
    if (from < j->nchunks) __atomic_sub_fetch(&j->remaining, j->nchunks - from, __ATOMIC_ACQ_REL);
    while (__atomic_load_n(&j->remaining, __ATOMIC_ACQUIRE) > __atomic_load_n(&g_stop_parked, __ATOMIC_ACQUIRE)) {
#ifdef _WIN32
        Sleep(1);
#else
        struct timespec ms = {0, 1000000};
        nanosleep(&ms, NULL);
#endif
    }
    if (__atomic_load_n(&g_stop_chunk, __ATOMIC_ACQUIRE) != c) park_forever();
}

#ifdef _WIN32
static DWORD WINAPI worker(LPVOID arg)
#else
static void *worker(void *arg)
#endif
{
    (void)arg;
    t_in_parallel = 1;
    prof_register("worker");
    run_slot *slot = &t_run;
    uint64_t seen = 0;
    mutex_lock(&g_mu);
    for (;;) {
        PROF_IDLE(1);
        while (g_gen == seen || g_job == NULL) {
            if (g_gen != seen) seen = g_gen; /* job already retired */
            cond_wait(&g_work, &g_mu);
        }
        PROF_IDLE(0);
        seen = g_gen;
        mim_job *j = g_job;
        j->active++;
        mutex_unlock(&g_mu);
        run_chunks(j, slot);
        conv_memo_clear(); /* (before the job is done: nothing of it kept) */
        mutex_lock(&g_mu);
        if (--j->active == 0) cond_broadcast(&g_done);
    }
    return 0;
}

static void start_pool(void) {
    mutex_init(&g_mu);
    cond_init(&g_work);
    cond_init(&g_done);
    for (int i = 1; i < g_nthreads; i++) {
#ifdef _WIN32
        HANDLE h = CreateThread(NULL, (SIZE_T)32 << 20, worker, NULL, STACK_SIZE_PARAM_IS_A_RESERVATION, NULL);
        if (h) CloseHandle(h);
#else
        pthread_t t;
        pthread_attr_t a;
        pthread_attr_init(&a);
        pthread_attr_setdetachstate(&a, PTHREAD_CREATE_DETACHED);
        /* native code may recurse (up to NATIVE_LIMIT frames) on workers */
        pthread_attr_setstacksize(&a, (size_t)32 << 20);
        pthread_create(&t, &a, worker, NULL);
        pthread_attr_destroy(&a);
#endif
    }
    g_started = 1;
}
#else /* no threads: locks are no-ops */
typedef int mim_mutex;
#define mutex_init(m) ((void)(m))
#define mutex_lock(m) ((void)(m))
#define mutex_unlock(m) ((void)(m))
#define mutex_trylock(m) ((void)(m), 1)
static void stop_in_order(void) {}
#endif /* MIM_THREADS */

/* Run fn over [0, n) in chunks of `grain`, in parallel when worthwhile.
 * Nested calls (from inside a parallel task) run sequentially. */
static void parallel_for_grain(int64_t n, int64_t grain, mim_task fn, void *ctx) {
    if (n <= 0) return;
#if defined(__x86_64__) || defined(__aarch64__)
    /* the task stays a call through its pointer: with the runtime in the
     * program's module (rtlink.rs) LLVM knew it and inlined the program's
     * kernel here, its loop then compiled inside this function and short
     * of registers (montecarlo +12% instructions); one call a chunk costs
     * nothing */
    __asm__("" : "+r"(fn));
#endif
    if (grain < 1) grain = 1;
    int64_t nchunks = (n + grain - 1) / grain;
#if MIM_THREADS
    if (g_nthreads > 1 && nchunks > 1 && !t_in_parallel) {
        if (!g_started) start_pool();
        mim_job j = {fn, ctx, n, nchunks, grain, 0, nchunks, 0};
        prof_job();
        mutex_lock(&g_mu);
        __atomic_store_n(&mim_fj_open, 0, __ATOMIC_RELAXED); /* no regions inside */
        g_job = &j;
        g_gen++;
        /* as many workers woken as there are chunks besides the one this
         * thread starts on: a pass of 3 chunks wakes 2, not the whole pool
         * (all of them then queueing on g_mu to find no chunk left: on 12
         * cores, as long in the kernel as in the program) */
        if (nchunks - 1 >= g_nthreads - 1) cond_broadcast(&g_work);
        else
            for (int64_t w = 0; w < nchunks - 1; w++) cond_signal(&g_work);
        mutex_unlock(&g_mu);
        t_in_parallel = 1;
        run_chunks(&j, &t_run);
        t_in_parallel = 0;
        mutex_lock(&g_mu);
        PROF_IDLE(1);
        while (__atomic_load_n(&j.remaining, __ATOMIC_ACQUIRE) > 0) cond_wait(&g_done, &g_mu);
        g_job = NULL; /* no new worker may attach */
        while (j.active > 0) cond_wait(&g_done, &g_mu);
        PROF_IDLE(0);
        __atomic_store_n(&mim_fj_open, 1, __ATOMIC_RELAXED);
        mutex_unlock(&g_mu);
        return;
    }
#endif
    int saved = t_in_parallel;
    t_in_parallel = 1; /* keep the semantics identical to the parallel path */
    for (int64_t c = 0; c < nchunks; c++) {
        int64_t lo = c * grain, hi = lo + grain;
        fn(ctx, lo, hi > n ? n : hi);
    }
    t_in_parallel = saved;
}

/* Fixed-size chunks: chunk boundaries never depend on the thread count, so
 * reductions are bit-reproducible. Used by the data-parallel kernels. */
static void parallel_for(int64_t n, mim_task fn, void *ctx) { parallel_for_grain(n, g_grain, fn, ctx); }

static int g_grain_forced = 0;

/* For expensive per-element work (calling compiled functions): aim for ~16
 * chunks per thread so the load balances even when elements cost unevenly. */
static int64_t fine_grain(int64_t n) {
    if (g_grain_forced) return g_grain;
    int64_t g = n / ((int64_t)g_nthreads * 16);
    return g < 1 ? 1 : g;
}

static void park_forever(void) {
    for (;;) {
#if MIM_THREADS && defined(_WIN32)
        Sleep(INFINITE);
#elif MIM_THREADS
        sleep(1000);
#endif
    }
}

static int64_t nchunks_of(int64_t n) { return n <= 0 ? 0 : (n + g_grain - 1) / g_grain; }

static void parallel_for(int64_t n, mim_task fn, void *ctx);

/* ==== compiler-generated (fused) kernels ===================================
 * The compiler fuses chains of elementwise array operations into one loop and
 * runs it with the same fixed-size chunks as the built-in kernels, so results
 * (including floating-point reductions) do not depend on the thread count. */
void mim_par_for(int64_t n, void (*f)(void *, int64_t, int64_t), void *ctx) { parallel_for(n, f, ctx); }
void mim_par_for_grain(int64_t n, int64_t grain, void (*f)(void *, int64_t, int64_t), void *ctx) { parallel_for_grain(n, grain, f, ctx); }

/* Chunks of `grain` (their boundaries fixed, so results never depend on the
 * number of threads), each thread taking one contiguous run of them: a pass
 * that writes fresh memory then faults its pages in one region per thread,
 * not interleaved with the others (a 100M-element scan: 0.28 s → 0.17 s on
 * 12 cores). */
typedef struct {
    mim_task f;
    void *ctx;
    int64_t grain;
} contig_ctx;

static void contig_run(void *c, int64_t lo, int64_t hi) {
    contig_ctx *k = (contig_ctx *)c;
    for (int64_t a = lo; a < hi; a += k->grain) k->f(k->ctx, a, a + k->grain < hi ? a + k->grain : hi);
}

void mim_par_for_contig(int64_t n, int64_t grain, void (*f)(void *, int64_t, int64_t), void *ctx) {
    if (grain < 1) grain = 1;
    int64_t nchunks = (n + grain - 1) / grain;
    int64_t t = g_nthreads > 0 ? g_nthreads : 1;
    int64_t per = (nchunks + t - 1) / t;
    contig_ctx k = {f, ctx, grain};
    parallel_for_grain(n, per * grain, contig_run, &k);
}

/* A compiled loop whose elements may each be much work (they call into
 * recursion): time the first elements, then share out the rest (in small
 * chunks: one element each when there are few) when that is worth waking
 * the threads, as mim_each_fn does. */
typedef struct {
    void (*f)(void *, int64_t, int64_t);
    void *ctx;
    int64_t from; /* the first element the pool takes */
} timed_ctx;

static void timed_range(void *c, int64_t lo, int64_t hi) {
    timed_ctx *t = (timed_ctx *)c;
    t->f(t->ctx, lo + t->from, hi + t->from);
}


/* (mimic_own.c: by the cost seen, as a short `¨` is shared out) */
void mim_par_for_timed(int64_t n, void (*f)(void *, int64_t, int64_t), void *ctx);

/* a pure `¨` over n elements, shared out when worth it (mimic_own.c) */
static void each_par(int64_t n, void (*range)(void *, int64_t, int64_t), void *ctx, void *key);
int64_t mim_par_grain(void);

/* ==== fork-join ===========================================================
 * Independent calls in one expression (`f(n - 1) + f(n - 2)`,
 * `Node(make(d - 1), make(d - 1))`) run in parallel. The compiler emits
 * three versions of such a function: the plain one, which may open a
 * fork-join region at its first such site (mim_fj_enter); a fork version,
 * used inside the region, which hands all but the last call of a site to
 * this thread's deque (mim_fj_fork) while it runs the last itself, then
 * takes back or waits for each (mim_fj_join); and a sequential version, used
 * below the depth `mim_fj_cut` and outside regions.
 *
 * The region borrows the thread pool as one job: every worker steals tasks
 * from the others' deques until the region closes. Inside a region,
 * data-parallel loops run sequentially (t_in_parallel), as in any task. */

/* A hint for compiled code: may a region open now? (more threads than one
 * and none in use; mim_fj_enter decides) */
int32_t mim_fj_open = 0;
/* The fork depth below which a fork version still forks (2^cut tasks). */
int32_t mim_fj_cut = 0;

typedef struct mim_fj_task {
    void (*fn)(void *);
    void *ctx;
    int32_t state; /* 0 queued, 1 taken, 2 done */
} mim_fj_task;
_Static_assert(sizeof(mim_fj_task) <= 32, "the compiler reserves 32 bytes per task");

#define FJ_CAP 1024
typedef struct {
    int32_t lock;
    int32_t top, bot;
    mim_fj_task *items[FJ_CAP];
    char pad[64];
} fj_deque;

static fj_deque *g_fjq = NULL;
static int32_t g_fj_done = 0;
static _Thread_local fj_deque *t_fj_q = NULL;
static _Thread_local int t_fj_nest = 0;
/* tiny regions are not worth opening: after one, skip the next few */
static _Thread_local int t_fj_skip = 0, t_fj_backoff = 0;

static inline void fj_relax(void) {
#if defined(__aarch64__)
    __asm__ __volatile__("yield");
#elif defined(__x86_64__) || defined(__i386__)
    __builtin_ia32_pause();
#endif
}

/* Waiting for work, politely: spin a little (a new task is taken at
 * once), then give the core away (other threads, other programs), then
 * sleep in short naps. `misses` counts the checks that found nothing. */
static void fj_idle_now(int misses);
static void fj_idle(int misses) {
    PROF_IDLE(1);
    fj_idle_now(misses);
    PROF_IDLE(0);
}

static void fj_idle_now(int misses) {
    if (misses < 64) {
        fj_relax();
    } else if (misses < 2048) {
#if MIM_THREADS && defined(_WIN32)
        SwitchToThread();
#elif MIM_THREADS
        sched_yield();
#endif
    } else {
#if MIM_THREADS && defined(_WIN32)
        /* a real nap, as nanosleep below: Sleep(0) returns at once when no
         * other thread waits, so idle workers spun on the core (or the
         * hyper-thread) the working ones need; Sleep(1) sleeps 1-15 ms */
        static _Thread_local HANDLE nap;
        if (!nap) nap = CreateWaitableTimerExW(NULL, NULL, 0x2 /* CREATE_WAITABLE_TIMER_HIGH_RESOLUTION */, TIMER_ALL_ACCESS);
        LARGE_INTEGER due;
        due.QuadPart = -200; /* 20 µs, in 100 ns units, relative */
        if (nap && SetWaitableTimer(nap, &due, 0, NULL, NULL, FALSE)) WaitForSingleObject(nap, INFINITE);
        else SwitchToThread();
#elif MIM_THREADS
        struct timespec ts = {0, 20000}; /* 20 µs */
        nanosleep(&ts, NULL);
#endif
    }
}

static inline void fj_lock(fj_deque *q) {
    while (__atomic_exchange_n(&q->lock, 1, __ATOMIC_ACQUIRE)) fj_relax();
}
static inline void fj_unlock(fj_deque *q) { __atomic_store_n(&q->lock, 0, __ATOMIC_RELEASE); }

static void fj_run(mim_fj_task *t) {
    t->fn(t->ctx);
    __atomic_store_n(&t->state, 2, __ATOMIC_RELEASE);
}

/* The oldest task of another thread's deque, if any. */
static mim_fj_task *fj_steal(fj_deque *self) {
    int n = g_nthreads;
    int start = (int)(((uintptr_t)self >> 6) % (uintptr_t)n);
    for (int k = 0; k < n; k++) {
        fj_deque *q = &g_fjq[(start + k) % n];
        if (q == self) continue;
        if (__atomic_load_n(&q->top, __ATOMIC_RELAXED) >= __atomic_load_n(&q->bot, __ATOMIC_RELAXED)) continue;
        fj_lock(q);
        mim_fj_task *t = NULL;
        if (q->top < q->bot) {
            t = q->items[q->top++];
            t->state = 1;
            if (q->top == q->bot) q->top = q->bot = 0;
        }
        fj_unlock(q);
        if (t) return t;
    }
    return NULL;
}

void mim_fj_fork(mim_fj_task *t, void (*fn)(void *), void *ctx) {
    t->fn = fn;
    t->ctx = ctx;
    t->state = 0;
    fj_deque *q = t_fj_q;
    if (q) {
        fj_lock(q);
        if (q->bot < FJ_CAP) {
            q->items[q->bot++] = t;
            fj_unlock(q);
            return;
        }
        fj_unlock(q);
    }
    fj_run(t); /* no region, or a full deque: run it now */
}

void mim_fj_join(mim_fj_task *t) {
    if (__atomic_load_n(&t->state, __ATOMIC_ACQUIRE) == 2) return;
    fj_deque *q = t_fj_q;
    if (q) {
        fj_lock(q);
        if (q->bot > q->top && q->items[q->bot - 1] == t) {
            q->bot--;
            if (q->top == q->bot) q->top = q->bot = 0;
            fj_unlock(q);
            fj_run(t);
            return;
        }
        fj_unlock(q);
    }
    /* stolen: help with other work until it is done (not too deep: each
     * task helped with runs on top of this stack) */
    int misses = 0;
    while (__atomic_load_n(&t->state, __ATOMIC_ACQUIRE) != 2) {
        mim_fj_task *o = (q && t_fj_nest < 8) ? fj_steal(q) : NULL;
        if (o) {
            t_fj_nest++;
            fj_run(o);
            t_fj_nest--;
            misses = 0;
        } else {
            fj_idle(misses++);
        }
    }
}

#if MIM_THREADS
/* One pool worker's part of a region: steal until it closes. */
static void fj_worker(void *ctx, int64_t lo, int64_t hi) {
    (void)ctx;
    (void)hi;
    fj_deque *self = &g_fjq[lo + 1];
    t_fj_q = self;
    int misses = 0;
    while (!__atomic_load_n(&g_fj_done, __ATOMIC_ACQUIRE)) {
        mim_fj_task *t = fj_steal(self);
        if (t) {
            fj_run(t);
            misses = 0;
        } else {
            fj_idle(misses++);
        }
    }
    t_fj_q = NULL;
}

static mim_job g_fj_job;
static struct timespec g_fj_start;
#endif

/* Open a region on this thread: 1 when it did (close it with mim_fj_leave). */
int32_t mim_fj_enter(void) {
#if MIM_THREADS
    if (g_nthreads <= 1 || t_in_parallel || t_fj_q) return 0;
    if (t_fj_skip > 0) {
        t_fj_skip--;
        return 0;
    }
    if (!g_started) start_pool();
    if (!g_fjq) {
        fj_deque *q = (fj_deque *)calloc((size_t)g_nthreads, sizeof(fj_deque));
        if (!q) return 0;
        g_fjq = q;
    }
    mutex_lock(&g_mu);
    if (g_job != NULL) { /* the pool is busy (another thread's loop) */
        mutex_unlock(&g_mu);
        return 0;
    }
    __atomic_store_n(&mim_fj_open, 0, __ATOMIC_RELAXED);
    __atomic_store_n(&g_fj_done, 0, __ATOMIC_RELAXED);
    int64_t w = g_nthreads - 1;
    mim_job j = {fj_worker, NULL, w, w, 1, 0, w, 0};
    prof_job();
    g_fj_job = j;
    g_job = &g_fj_job;
    g_gen++;
    cond_broadcast(&g_work);
    mutex_unlock(&g_mu);
    t_in_parallel = 1;
    t_fj_q = &g_fjq[0];
    clock_gettime(CLOCK_MONOTONIC, &g_fj_start);
    return 1;
#else
    return 0;
#endif
}

void mim_fj_leave(void) {
#if MIM_THREADS
    __atomic_store_n(&g_fj_done, 1, __ATOMIC_RELEASE);
    run_chunks(&g_fj_job, &t_run); /* workers that never came: their parts end at once */
    mutex_lock(&g_mu);
    while (__atomic_load_n(&g_fj_job.remaining, __ATOMIC_ACQUIRE) > 0) cond_wait(&g_done, &g_mu);
    g_job = NULL;
    while (g_fj_job.active > 0) cond_wait(&g_done, &g_mu);
    mutex_unlock(&g_mu);
    t_fj_q = NULL;
    t_in_parallel = 0;
    __atomic_store_n(&mim_fj_open, 1, __ATOMIC_RELAXED);
    struct timespec b;
    clock_gettime(CLOCK_MONOTONIC, &b);
    int64_t ns = (int64_t)(b.tv_sec - g_fj_start.tv_sec) * 1000000000 + (b.tv_nsec - g_fj_start.tv_nsec);
    if (ns < 200000) {
        t_fj_backoff = t_fj_backoff ? (t_fj_backoff < 4096 ? t_fj_backoff * 2 : 4096) : 1;
        t_fj_skip = t_fj_backoff;
    } else {
        t_fj_backoff = 0;
    }
#endif
}

/* ==== allocation & refcounting ===========================================
 *
 * - one malloc per value: header and elements live in the same block;
 * - small blocks (scalars, short strings) are recycled through a
 *   per-thread free list, so the hot path never touches the global heap;
 * - the live-array count used by the leak check is kept per thread
 *   (cache-line padded) instead of in one contended atomic.
 */

/* bytes an element, by dtype: one load from a table (a switch over the
 * dtypes, once complex numbers were added, became compares on every
 * allocation and every push) */
static const uint8_t g_elsize[32] = {
    [MIM_I64] = 8, [MIM_F64] = 8, [MIM_BOOL] = 1, [MIM_CHAR] = 1,
    [MIM_BOXED] = sizeof(void *), [MIM_OBJ] = sizeof(void *), [MIM_FN] = sizeof(void *),
    [MIM_MAP] = sizeof(uint64_t), /* (a map's words: 8 bytes on every target, mimic_std.c) */
    [MIM_U8] = 1, [MIM_F32] = 4, [MIM_I32] = 4, [MIM_C128] = 16, [MIM_C64] = 8,
    [MIM_I8] = 1, [MIM_I16] = 2, [MIM_U16] = 2, [MIM_U32] = 4, [MIM_U64] = 8,
    [MIM_RECS] = 8, [19] = 1, [20] = 1, [21] = 1, [22] = 1, [23] = 1, [24] = 1, [25] = 1,
    [26] = 1, [27] = 1, [28] = 1, [29] = 1, [30] = 1, [31] = 1,
};

static inline size_t elsize(int dt) { return g_elsize[dt & 31]; }

#define FREE_LIST_CAP (1 << 18) /* blocks per size class and thread; also in the compiler (release_fn) */
#define MAX_SLOTS 257

/* per-thread counters, padded to 128-byte lines (Apple Silicon) */
typedef struct { int64_t n; int64_t nodes; int64_t itrs; int64_t bytes; int64_t allocs; char pad[88]; } padded_count;
static padded_count g_live_slots[MAX_SLOTS];
static int g_next_slot = 0;
/* Everything the allocator keeps per thread, in one place: one thread-local
 * lookup per allocation (each lookup is a call on some systems). Blocks are
 * kept in free lists by size class: payloads of 16, 32, 48, … 256 bytes (16
 * classes, 16 bytes apart), then 320, 384, 448, 512, 640, 768, 896 and 1024
 * (a quarter apart). With classes of 16, 64 and 256 only, a value of 65
 * bytes took a 256-byte block: headers' 400,000 packets of 40 to 127 bytes
 * filled 113 MB, where their bytes are 34 MB, and each pass over them read
 * three times the memory (2.5 times C's wall time for 1.22 times its
 * instructions). The compiler's inline allocator serves the first 16. */
#define SIZE_CLASSES 24
#define INLINE_CLASSES 16 /* classes up to 256 bytes: also in the compiler (size_class_of) */
#define POOL_MAX 1024     /* the largest class's payload */
static const size_t class_bytes[SIZE_CLASSES] = {16, 32, 48, 64, 80, 96, 112, 128, 144, 160, 176, 192, 208, 224, 240, 256, 320, 384, 448, 512, 640, 768, 896, 1024};

typedef struct {
    mim_val *free[SIZE_CLASSES];
    int free_len[SIZE_CLASSES];
    padded_count *live;        /* this thread's live-value counter */
} heap_state;

static _Thread_local heap_state t_heap;

static padded_count *live_of(heap_state *h) {
    if (!h->live) {
        int s = __atomic_fetch_add(&g_next_slot, 1, __ATOMIC_RELAXED);
        h->live = &g_live_slots[s < MAX_SLOTS ? s : MAX_SLOTS - 1];
    }
    return h->live;
}

static padded_count *live_slot(void) { return live_of(&t_heap); }

/* This thread's heap, for compiled code: a function fetches it where it
 * allocates or frees (the compiler merges the fetches and lifts them out of
 * loops), and then allocates and frees short vectors inline (codegen: alloc_vec_fn and
 * release_fn mirror alloc and dealloc below for that case). A coroutine
 * never moves between threads, so the pointer stays right for the whole
 * call. The layout is shared with the compiler: keep them in step. */
_Static_assert(SIZE_CLASSES == 24 && INLINE_CLASSES == 16, "the compiler's inline allocator knows 24 size classes, the first 16 16 bytes apart");
_Static_assert(offsetof(heap_state, free_len) == SIZE_CLASSES * sizeof(void *), "heap_state layout is shared with the compiler");
_Static_assert(offsetof(padded_count, n) == 0, "padded_count layout is shared with the compiler");
heap_state *mim_heap(void) {
    heap_state *h = &t_heap;
    live_of(h);
    return h;
}

/* ==== coverage (`mimic test --coverage`) ===================================
 * A coverage build counts each line of the program's code in a counter of
 * its own; a constructor hands the table to the runtime before main. With
 * MIMIC_COVERAGE=<folder>, the counts are written at exit to
 * <folder>/<process id>.cov, one "counter count" per line. */
static int64_t *const *g_cov;
static int64_t g_cov_n;
static const char *g_cov_dir;

static void cov_write(void) {
    char path[4096];
#ifdef _WIN32
    long pid = (long)GetCurrentProcessId();
#elif defined(__wasi__)
    long pid = 1;
#else
    long pid = (long)getpid();
#endif
    snprintf(path, sizeof path, "%s/%ld.cov", g_cov_dir, pid);
    FILE *f = fopen(path, "w");
    if (!f) return;
    for (int64_t i = 0; i < g_cov_n; i++) {
        int64_t n = __atomic_load_n(g_cov[i], __ATOMIC_RELAXED);
        if (n) fprintf(f, "%lld %lld\n", (long long)i, (long long)n);
    }
    fclose(f);
}

void mim_cov_register(int64_t *const *table, int64_t n) {
    const char *dir = getenv("MIMIC_COVERAGE");
    if (!dir || !*dir) return;
    g_cov = table;
    g_cov_n = n;
    g_cov_dir = dir;
    atexit(cov_write);
}

#if MIM_PROF
/* Whether the frame at `fp` (its caller's frame pointer, then the return
 * address: 16 bytes) lies inside [lo, hi), aligned. Written so that it
 * cannot wrap: code that keeps no frame pointer (a system library's, or
 * C's) uses the register for anything, and a value near the top of the
 * address space (-8) passed `fp + 16 <= hi` as 8 <= hi, and the walk read
 * 0xfffffffffffffff8 (an access violation in the sampler on Windows). */
static inline int prof_frame_in(uintptr_t fp, uintptr_t lo, uintptr_t hi) {
    return (fp & 7) == 0 && fp >= lo && fp < hi && hi - fp >= 16;
}

/* One sample: pc, then the return addresses up the frame-pointer chain
 * (each frame: the caller's frame pointer, then the return address),
 * never outside [sp, hi). */
static void prof_record(int id, uint64_t pc, uint64_t lr, uintptr_t fp, uintptr_t sp) {
    prof_thread *t = &g_prof_threads[id];
    if (t->idle && *t->idle) {
        __atomic_fetch_add(&t->waiting, 1, __ATOMIC_RELAXED);
        return;
    }
    int64_t k = __atomic_fetch_add(&g_prof_n, 1, __ATOMIC_RELAXED);
    if (k >= g_prof_cap) return;
    prof_sample *s = &g_prof[k];
    int d = 0;
    s->pc[d++] = pc;
    /* arm64: a function that calls nothing keeps no frame; its caller is in
     * the link register (elsewhere it names this function again: harmless) */
    if (lr) s->pc[d++] = lr - 1;
    uintptr_t hi = t->co_hi ? t->co_hi : t->hi;
    while (d < PROF_DEPTH && prof_frame_in(fp, sp, hi)) {
        uintptr_t next = ((uintptr_t *)fp)[0];
        uintptr_t ret = ((uintptr_t *)fp)[1];
        if (!ret) break;
        s->pc[d++] = (uint64_t)ret - 1; /* inside the call */
        if (next <= fp) break;
        fp = next;
    }
    if (t->worker)
        for (int k = 0; k < g_prof_job_depth && d < PROF_DEPTH; k++) s->pc[d++] = g_prof_job[k];
    s->thread = (uint16_t)id;
    s->idle = 0;
    s->depth = (uint8_t)d;
}

#ifndef _WIN32
static void prof_signal(int sig, siginfo_t *si, void *ucv) {
    (void)sig;
    (void)si;
    int id = t_prof_id;
    if (id < 0 || __atomic_load_n(&g_prof_stop, __ATOMIC_RELAXED)) return;
    ucontext_t *uc = (ucontext_t *)ucv;
    uint64_t pc = 0, lr = 0;
    uintptr_t fp = 0, sp = 0;
#if defined(__APPLE__) && defined(__aarch64__)
    pc = uc->uc_mcontext->__ss.__pc;
    lr = uc->uc_mcontext->__ss.__lr;
    fp = uc->uc_mcontext->__ss.__fp;
    sp = uc->uc_mcontext->__ss.__sp;
#elif defined(__APPLE__) && defined(__x86_64__)
    pc = uc->uc_mcontext->__ss.__rip;
    fp = uc->uc_mcontext->__ss.__rbp;
    sp = uc->uc_mcontext->__ss.__rsp;
#elif defined(__linux__) && defined(__x86_64__)
    pc = (uint64_t)uc->uc_mcontext.gregs[16]; /* REG_RIP */
    fp = (uintptr_t)uc->uc_mcontext.gregs[10]; /* REG_RBP */
    sp = (uintptr_t)uc->uc_mcontext.gregs[15]; /* REG_RSP */
#elif defined(__linux__) && defined(__aarch64__)
    pc = uc->uc_mcontext.pc;
    lr = uc->uc_mcontext.regs[30];
    fp = (uintptr_t)uc->uc_mcontext.regs[29];
    sp = (uintptr_t)uc->uc_mcontext.sp;
#else
    (void)uc;
#endif
    int saved = errno;
    prof_record(id, pc, lr, fp, sp);
    errno = saved;
}
#endif

/* Make this thread one the sampler interrupts. */
static void prof_register(const char *name) {
    if (!mim_prof_on || t_prof_id >= 0) return;
    int id = __atomic_fetch_add(&g_prof_nthreads, 1, __ATOMIC_RELAXED);
    if (id >= PROF_THREADS) return;
    prof_thread *t = &g_prof_threads[id];
    volatile char here = 0;
#ifdef _WIN32
    NT_TIB *tib = (NT_TIB *)NtCurrentTeb();
    t->hi = (uintptr_t)tib->StackBase;
    DuplicateHandle(GetCurrentProcess(), GetCurrentThread(), GetCurrentProcess(), &t->h, 0, FALSE, DUPLICATE_SAME_ACCESS);
#elif defined(__APPLE__)
    t->hi = (uintptr_t)pthread_get_stackaddr_np(pthread_self());
    t->th = pthread_self();
#else
    /* the stack above this frame: what calls the thread's code */
    t->hi = (uintptr_t)&here + ((uintptr_t)1 << 16);
    t->th = pthread_self();
#endif
    (void)here;
    snprintf(t->name, sizeof t->name, "%s", name);
    t->worker = strcmp(name, "worker") == 0;
    t_prof_idle = 0;
    t->idle = &t_prof_idle;
    t_prof_id = id;
    __atomic_store_n(&t->ready, 1, __ATOMIC_RELEASE);
}

/* Remember this thread's stack as the one a new job comes from. */
static void prof_job(void) {
    if (!mim_prof_on) return;
    uintptr_t fp = (uintptr_t)__builtin_frame_address(0);
    uintptr_t hi = t_prof_id >= 0 && t_prof_id < PROF_THREADS ? g_prof_threads[t_prof_id].hi : fp + ((uintptr_t)1 << 20);
    int d = 0;
    while (d < PROF_JOB_DEPTH && fp && prof_frame_in(fp, 0, hi)) {
        uintptr_t next = ((uintptr_t *)fp)[0];
        uintptr_t ret = ((uintptr_t *)fp)[1];
        if (!ret) break;
        g_prof_job[d++] = (uint64_t)ret - 1;
        if (next <= fp) break;
        fp = next;
    }
    g_prof_job_depth = d;
}

/* This thread now runs on a coroutine's stack, whose top is `top` (0: on
 * its own stack again), so samples follow the coroutine's frames. */
static void prof_stack_top(uintptr_t top) {
    int id = t_prof_id;
    if (id >= 0 && id < PROF_THREADS) g_prof_threads[id].co_hi = top;
}

/* Before a registered thread ends. */
static void prof_unregister(void) {
    int id = t_prof_id;
    if (id < 0 || id >= PROF_THREADS) return;
    /* the sampler holds `ready` at 2 while it interrupts the thread */
    int one = 1;
    while (!__atomic_compare_exchange_n(&g_prof_threads[id].ready, &one, 0, 0, __ATOMIC_ACQ_REL, __ATOMIC_ACQUIRE)) {
        if (one == 0) break;
        one = 1;
    }
    t_prof_id = -1;
}

/* Ctrl-C while profiling: the sampler writes the profile and ends the
 * program, as after `--for` (a program's own os::on_interrupt replaces it) */
#ifdef _WIN32
static BOOL WINAPI prof_console(DWORD ev) {
    if (ev != CTRL_C_EVENT && ev != CTRL_BREAK_EVENT) return FALSE;
    g_prof_quit = 1;
    return TRUE;
}
#else
static void prof_interrupt(int sig) {
    (void)sig;
    g_prof_quit = 1;
}
#endif

static int prof_stop_asked(void) {
    if (g_prof_quit) return 1;
    /* the stop file: looked for about 30 times a second */
    if (!g_prof_stop_path || g_prof_rounds % (g_prof_hz / 30 + 1)) return 0;
#ifdef _WIN32
    return GetFileAttributesA(g_prof_stop_path) != INVALID_FILE_ATTRIBUTES;
#else
    return access(g_prof_stop_path, F_OK) == 0;
#endif
}

#ifdef _WIN32
static DWORD WINAPI prof_sampler(LPVOID arg)
#else
static void *prof_sampler(void *arg)
#endif
{
    (void)arg;
#ifdef __APPLE__
    /* ahead of the workers when every core is busy */
    pthread_set_qos_class_self_np(QOS_CLASS_USER_INTERACTIVE, 0);
#elif defined(_WIN32)
    SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_TIME_CRITICAL);
#endif
    int64_t period = 1000000000LL / g_prof_hz;
    while (!__atomic_load_n(&g_prof_stop, __ATOMIC_ACQUIRE)) {
#ifdef _WIN32
        Sleep((DWORD)(period / 1000000 > 0 ? period / 1000000 : 1));
#else
        struct timespec ts = {(time_t)(period / 1000000000LL), (long)(period % 1000000000LL)};
        nanosleep(&ts, NULL);
#endif
        int n = __atomic_load_n(&g_prof_nthreads, __ATOMIC_ACQUIRE);
        if (n > PROF_THREADS) n = PROF_THREADS;
        g_prof_rounds++;
        /* a program that does not end by itself (a server): `mimic profile
         * --for N` sets MIMIC_PROFILE_FOR; after N seconds of the program's
         * own time the profile is written and the program ends here */
        if ((g_prof_for_ns > 0 && prof_now() - g_prof_t0 >= g_prof_for_ns) || prof_stop_asked()) {
            __atomic_store_n(&g_prof_stop, 1, __ATOMIC_RELEASE);
            prof_dump();
            fflush(NULL);
            _exit(0);
        }
        for (int i = 0; i < n; i++) {
            prof_thread *t = &g_prof_threads[i];
            int one = 1;
            if (!__atomic_compare_exchange_n(&t->ready, &one, 2, 0, __ATOMIC_ACQ_REL, __ATOMIC_ACQUIRE)) continue;
#ifdef _WIN32
            if (SuspendThread(t->h) != (DWORD)-1) {
                CONTEXT c;
                memset(&c, 0, sizeof c);
                c.ContextFlags = CONTEXT_CONTROL | CONTEXT_INTEGER;
                if (GetThreadContext(t->h, &c)) {
#if defined(_M_ARM64) || defined(__aarch64__)
                    prof_record(i, c.Pc, c.Lr, (uintptr_t)c.Fp, (uintptr_t)c.Sp);
#else
                    prof_record(i, c.Rip, 0, (uintptr_t)c.Rbp, (uintptr_t)c.Rsp);
#endif
                }
                ResumeThread(t->h);
            }
#else
            pthread_kill(t->th, SIGPROF);
#endif
            __atomic_store_n(&t->ready, 1, __ATOMIC_RELEASE);
        }
    }
    return 0;
}

#ifndef _WIN32
static pthread_t g_prof_thread;
#else
static HANDLE g_prof_thread;
#endif

static void prof_write(void) {
    if (!mim_prof_on || __atomic_load_n(&g_prof_stop, __ATOMIC_ACQUIRE)) return;
    __atomic_store_n(&g_prof_stop, 1, __ATOMIC_RELEASE);
#ifdef _WIN32
    WaitForSingleObject(g_prof_thread, INFINITE);
#else
    pthread_join(g_prof_thread, NULL);
#endif
    prof_dump();
}

/* The samples and counters, to the profile file. */
static void prof_dump(void) {
    int64_t wall = prof_now() - g_prof_t0;
    FILE *f = fopen(g_prof_path, "wb");
    if (!f) {
        fprintf(stderr, "mimic: cannot write the profile to %s\n", g_prof_path);
        return;
    }
    int64_t n = __atomic_load_n(&g_prof_n, __ATOMIC_ACQUIRE);
    int64_t lost = n > g_prof_cap ? n - g_prof_cap : 0;
    if (n > g_prof_cap) n = g_prof_cap;
    int nt = g_prof_nthreads < PROF_THREADS ? g_prof_nthreads : PROF_THREADS;
    int64_t bytes = 0, allocs = 0;
    for (int i = 0; i < MAX_SLOTS; i++) {
        bytes += __atomic_load_n(&g_live_slots[i].bytes, __ATOMIC_RELAXED);
        allocs += __atomic_load_n(&g_live_slots[i].allocs, __ATOMIC_RELAXED);
    }
    fprintf(f, "mimic-profile 1\nhz %lld\nwall_ns %lld\nanchor %llx\n", (long long)g_prof_hz, (long long)wall, (unsigned long long)(uintptr_t)&mim_rt_init);
    fprintf(f, "counter alloc_bytes %lld\ncounter allocs %lld\n", (long long)bytes, (long long)allocs);
    fprintf(f, "counter copy_bytes %lld\ncounter copies %lld\n", (long long)mim_prof_copy_bytes, (long long)mim_prof_copies);
    fprintf(f, "counter gpu_ns %lld\ncounter gpu_kernels %lld\ncounter gpu_bytes %lld\n", (long long)mim_prof_gpu_ns, (long long)mim_prof_gpu_kernels, (long long)mim_prof_gpu_bytes);
    fprintf(f, "counter lost %lld\ncounter rounds %lld\n", (long long)lost, (long long)g_prof_rounds);
#if MIM_DLBLAS
    /* addresses outside the program (system libraries): named here, where
     * the loaded libraries are known. dladdr is found at run time and given
     * its Dl_info's four fields by hand: glibc declares them only with
     * _GNU_SOURCE, which would change other functions of the runtime. */
    {
        typedef struct { const char *fname; void *fbase; const char *sname; void *saddr; } dl_info;
        void *me = dlopen(NULL, RTLD_LAZY);
        int (*addr_of)(const void *, dl_info *) = me ? (int (*)(const void *, dl_info *))dlsym(me, "dladdr") : NULL;
        dl_info self;
        void *base = addr_of && addr_of((void *)&mim_rt_init, &self) ? self.fbase : NULL;
        int64_t cap = 1 << 14, used = 0;
        uint64_t *seen = addr_of ? (uint64_t *)calloc((size_t)cap, sizeof(uint64_t)) : NULL;
        for (int64_t i = 0; seen && i < n && used < cap / 2; i++)
            for (int k = 0; k < g_prof[i].depth && used < cap / 2; k++) {
                uint64_t pc = g_prof[i].pc[k];
                dl_info di;
                /* (outside the program, named or not: a library's code
                 * without a symbol is said to be that library's, not taken
                 * for the program's last symbol) */
                if (!pc) continue;
                int known = addr_of((void *)(uintptr_t)pc, &di);
                if (known && di.fbase == base) continue;
                if (!known) di.fname = di.sname = NULL;
                uint64_t h = (pc * 0x9E3779B97F4A7C15ull) & (uint64_t)(cap - 1);
                while (seen[h] && seen[h] != pc) h = (h + 1) & (uint64_t)(cap - 1);
                if (seen[h]) continue;
                seen[h] = pc;
                used++;
                const char *lib = di.fname ? strrchr(di.fname, '/') : NULL;
                fprintf(f, "sym %llx %s %s\n", (unsigned long long)pc, lib ? lib + 1 : "?", di.sname ? di.sname : "?");
            }
        free(seen);
    }
#endif
    for (int i = 0; i < nt; i++) fprintf(f, "thread %d %lld %s\n", i, (long long)g_prof_threads[i].waiting, g_prof_threads[i].name);
    fprintf(f, "samples %lld %d\n", (long long)n, PROF_DEPTH);
    fwrite(g_prof, sizeof(prof_sample), (size_t)n, f);
    fclose(f);
}

static void prof_start(const char *path) {
    g_prof_path = path;
    const char *pfor = getenv("MIMIC_PROFILE_FOR");
    if (pfor && atof(pfor) > 0) g_prof_for_ns = (int64_t)(atof(pfor) * 1e9);
    const char *pstop = getenv("MIMIC_PROFILE_STOP");
    if (pstop && *pstop) g_prof_stop_path = pstop;
    const char *hz = getenv("MIMIC_PROFILE_HZ");
    if (hz && atoll(hz) > 0) g_prof_hz = atoll(hz) > 20000 ? 20000 : atoll(hz);
    g_prof_cap = (int64_t)1 << 20; /* about 200 MB of address space, touched as used */
#ifdef _WIN32
    g_prof = (prof_sample *)VirtualAlloc(NULL, (size_t)g_prof_cap * sizeof(prof_sample), MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE);
#else
    g_prof = (prof_sample *)mmap(NULL, (size_t)g_prof_cap * sizeof(prof_sample), PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANON, -1, 0);
    if ((void *)g_prof == MAP_FAILED) g_prof = NULL;
#endif
    if (!g_prof) return;
#ifndef _WIN32
    struct sigaction sa;
    memset(&sa, 0, sizeof sa);
    sa.sa_sigaction = prof_signal;
    sa.sa_flags = SA_SIGINFO | SA_RESTART;
    sigemptyset(&sa.sa_mask);
    sigaction(SIGPROF, &sa, NULL);
    struct sigaction si;
    memset(&si, 0, sizeof si);
    si.sa_handler = prof_interrupt;
    sigemptyset(&si.sa_mask);
    si.sa_flags = SA_RESTART;
    sigaction(SIGINT, &si, NULL);
#else
    SetConsoleCtrlHandler(prof_console, TRUE);
#endif
    mim_prof_on = 1;
    g_prof_t0 = prof_now();
    prof_register("main");
#ifdef _WIN32
    g_prof_thread = CreateThread(NULL, 0, prof_sampler, NULL, 0, NULL);
#else
    pthread_create(&g_prof_thread, NULL, prof_sampler, NULL);
#endif
    atexit(prof_write);
}
#else
static void prof_register(const char *name) { (void)name; }
static void prof_job(void) {}
static void prof_stack_top(uintptr_t top) { (void)top; }
static void prof_unregister(void) {}
static void prof_start(const char *path) { (void)path; }
#endif

/* The class of each payload size up to 1 KB (SIZE_CLASSES past it), by its 16-byte step
 * (`(bytes + 15) >> 4`): one load (with the three ranges worked out inline,
 * clang stopped inlining alloc into mim_str and the like, and url, http_parse
 * and csv ran 4-8% more instructions). Texts keep the classes of 16, 64 and
 * 256 bytes up to 256: a text is built by appending to it, in place while
 * its block has room, and a request line of 90 bytes followed by its headers
 * took a 96-byte block and was copied at the first append (http_parse made
 * 34 MB more). The compiler's inline allocator and its in-place appends do
 * the same (size_class_of, alloc_vec_fn, text_pool_room). */
static const uint8_t g_class_of[65] = {0, 0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 16, 16, 16, 17, 17, 17, 17, 18, 18, 18, 18, 19, 19, 19, 19, 20, 20, 20, 20, 20, 20, 20, 20, 21, 21, 21, 21, 21, 21, 21, 21, 22, 22, 22, 22, 22, 22, 22, 22, 23, 23, 23, 23, 23, 23, 23, 23};
static const uint8_t g_text_class_of[65] = {0, 0, 3, 3, 3, 15, 15, 15, 15, 15, 15, 15, 15, 15, 15, 15, 15, 16, 16, 16, 16, 17, 17, 17, 17, 18, 18, 18, 18, 19, 19, 19, 19, 20, 20, 20, 20, 20, 20, 20, 20, 21, 21, 21, 21, 21, 21, 21, 21, 22, 22, 22, 22, 22, 22, 22, 22, 23, 23, 23, 23, 23, 23, 23, 23};
static inline int size_class(size_t bytes) { return bytes <= POOL_MAX ? g_class_of[(bytes + 15) >> 4] : SIZE_CLASSES; }
static inline int class_of(int dt, size_t bytes) {
    /* worked out without a table: 16 bytes or less (most texts and small
     * lists, one compare) and the 16-byte steps to 256 of anything but a
     * text (a table's load, and the choice of table by kind, cost the many
     * small texts of url, http_parse and csv 3-4% more instructions at
     * their allocating and freeing). A text's 64 and 256 computed here
     * instead of read from its table cost http_parse 2.5% more */
    if (__builtin_expect(bytes <= 16, 1)) return 0;
    if (bytes > POOL_MAX) return SIZE_CLASSES;
    if (dt != MIM_CHAR && bytes <= 256) return (int)((bytes - 1) >> 4);
    return (dt == MIM_CHAR ? g_text_class_of : g_class_of)[(bytes + 15) >> 4];
}

/* Payload bytes: vectors of 1-byte elements (text, bytes, truth values) get
 * one more, kept 0, so text is NUL-terminated for C. The compiler's inline
 * allocator (alloc_vec_fn, release_fn) computes the same. */
static inline size_t payload_bytes(int dtype, int64_t len) {
    size_t es = elsize(dtype);
    return (size_t)len * es + (es == 1);
}

/* Small blocks are carved from chunks and never go back to malloc: a free
 * list that grows past FREE_LIST_CAP hands the whole list to a shared pool,
 * and an empty one takes a batch from there before it carves a new chunk.
 * (Threads never contend in malloc for small values.) */
#define CHUNK_BYTES (256 * 1024)
#if defined(__linux__) && defined(MADV_HUGEPAGE)
#define HUGE_CHUNK ((size_t)2 << 20) /* (a 2 MB page; chunks of two) */
#define HUGE_AFTER 4                 /* chunks of 256 KB first */
static __thread int t_chunks[SIZE_CLASSES];
#endif
/* the part of this thread's last chunk of each class not yet handed out */
static __thread char *t_carve[SIZE_CLASSES], *t_carve_end[SIZE_CLASSES];
#define POOL_BATCH 4096
typedef struct {
    int32_t lock;
    int64_t n;
    mim_val *head;
    char pad[104];
} block_pool;
static block_pool g_pool[SIZE_CLASSES];

static inline void pool_lock(block_pool *p) {
    while (__atomic_exchange_n(&p->lock, 1, __ATOMIC_ACQUIRE)) {
    }
}
static inline void pool_unlock(block_pool *p) { __atomic_store_n(&p->lock, 0, __ATOMIC_RELEASE); }

/* Hand this thread's list of class c to the pool. */
static void pool_give(heap_state *h, int c) {
    mim_val *head = h->free[c];
    if (!head) return;
    mim_val *tail = head;
    while (*(mim_val **)tail) tail = *(mim_val **)tail;
    block_pool *p = &g_pool[c];
    pool_lock(p);
    *(mim_val **)tail = p->head;
    p->head = head;
    p->n += h->free_len[c];
    pool_unlock(p);
    h->free[c] = NULL;
    h->free_len[c] = 0;
}

static void carve(heap_state *h, int c);

/* Fill this thread's empty list of class c: a batch from the pool, or
 * blocks of its chunk. */
static void refill(heap_state *h, int c) {
    block_pool *p = &g_pool[c];
    if (__atomic_load_n(&p->n, __ATOMIC_RELAXED) > 0) {
        pool_lock(p);
        mim_val *head = p->head, *tail = NULL, *v = head;
        int k = 0;
        while (v && k < POOL_BATCH) {
            tail = v;
            v = *(mim_val **)v;
            k++;
        }
        if (tail) {
            p->head = v;
            p->n -= k;
            *(mim_val **)tail = h->free[c];
            h->free[c] = head;
            h->free_len[c] += k;
        }
        pool_unlock(p);
        if (k) return;
    }
    carve(h, c);
}

/* Blocks of class c onto this thread's empty list, from its last chunk (a
 * new one when that is used up). */
static void carve(heap_state *h, int c) {
    size_t block = sizeof(mim_val) + class_bytes[c];
    if (!t_carve[c] || t_carve[c] + block > t_carve_end[c]) {
        size_t nb = CHUNK_BYTES / block;
        char *chunk = NULL;
#if defined(__linux__) && defined(MADV_HUGEPAGE)
        /* a thread past a megabyte of one size's blocks: chunks of 4 MB on 2 MB
         * pages, as big blocks have (mim_big_pages). Each 4 KB of a chunk
         * faulted on its first touch, the kernel zeroing it: brackets' 57 MB of
         * texts and tuples, 8% of its time on Linux */
        if (++t_chunks[c] > HUGE_AFTER) {
            chunk = (char *)aligned_alloc(HUGE_CHUNK, HUGE_CHUNK * 2);
            if (chunk) {
                madvise(chunk, HUGE_CHUNK * 2, MADV_HUGEPAGE);
                nb = HUGE_CHUNK * 2 / block;
            }
        }
#endif
        if (!chunk) chunk = (char *)malloc(nb * block);
        if (!chunk) mim_panic("out of memory");
        t_carve[c] = chunk;
        t_carve_end[c] = chunk + nb * block;
    }
    /* a part of the chunk at a time (16 KB of blocks): a chunk linked whole
     * touched all its pages, 256 KB for each size used once, which with 24
     * classes was a millisecond of page faults for a small program */
    size_t nb = (size_t)(t_carve_end[c] - t_carve[c]) / block, most = 16384 / block;
    if (most < 8) most = 8;
    if (nb > most) nb = most;
    char *from = t_carve[c];
    t_carve[c] = from + nb * block;
    for (size_t i = nb; i-- > 0;) {
        mim_val *b = (mim_val *)(from + i * block);
        *(mim_val **)b = h->free[c];
        h->free[c] = b;
    }
    h->free_len[c] += (int)nb;
}

/* MIMIC_COUNT_RC=1 builds also count the values made while a loop's step
 * runs (evolve, settle; the compiled code marks each step): a loop in its
 * steady state should make none. Other builds: nothing. */
#ifdef MIM_COUNT_RC
static int64_t g_loop_steps, g_step_made;
/* (inside a step; inside a loop's first step, whose copy of a start still
 * shared elsewhere is not the steady state: not counted) */
static __thread int32_t t_in_step, t_first;
int32_t mim_step_enter(int32_t first) {
    __atomic_fetch_add(&g_loop_steps, 1, __ATOMIC_RELAXED);
    int32_t old = t_first;
    t_first = first;
    t_in_step++;
    return old;
}
void mim_step_exit(int32_t old) {
    t_in_step--;
    t_first = old;
}
#endif

/* Blocks of values past the pools: malloc's, except for a block of a
 * megabyte or more (on Windows, Linux and macOS), which gets address space
 * of its own, reserved four times over (64 MB at least) and committed as it
 * is used. Growing it (push, concat onto it) then commits more pages in
 * place: Windows' heap moved such a block at every doubling, copying it and
 * touching fresh pages for it (a list of 10 million numbers built by push:
 * twice its size in page faults, and its size again in copies). The blocks
 * are listed, so that freeing or growing one can tell them from malloc's.
 * On Linux and macOS the whole reservation is mapped at once (the system
 * gives a page only at its first touch), so committing is counting. */
#if defined(_WIN32) || ((defined(__linux__) || defined(__APPLE__)) && !defined(__wasi__))
#define MIM_VM 1
#ifdef _WIN32
#include <malloc.h>
#define vm_pause() YieldProcessor()
/* the bytes of a block of malloc's */
#define vm_msize(p) _msize(p)
static char *vm_os_reserve(size_t res) { return (char *)VirtualAlloc(NULL, res, MEM_RESERVE, PAGE_READWRITE); }
static int vm_os_commit(char *at, size_t n) { return VirtualAlloc(at, n, MEM_COMMIT, PAGE_READWRITE) != NULL; }
static void vm_os_release(char *base, size_t res) {
    (void)res;
    VirtualFree(base, 0, MEM_RELEASE);
}
#else
#if defined(__APPLE__)
#include <malloc/malloc.h>
#define vm_msize(p) malloc_size(p)
#else
#include <malloc.h>
#define vm_msize(p) malloc_usable_size(p)
#endif
#if defined(__x86_64__) || defined(__i386__)
#define vm_pause() __builtin_ia32_pause()
#elif defined(__aarch64__)
#define vm_pause() __asm__ __volatile__("yield")
#else
#define vm_pause() ((void)0)
#endif
#ifndef MAP_NORESERVE
#define MAP_NORESERVE 0
#endif
/* (on a 2 MB boundary, so that Linux can back it with 2 MB pages,
 * mim_big_pages: mapped 2 MB longer, the ends past the boundary let go) */
static char *vm_os_reserve(size_t res) {
    const size_t huge = (size_t)2 << 20;
    char *m = (char *)mmap(NULL, res + huge, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS | MAP_NORESERVE, -1, 0);
    if (m == (char *)MAP_FAILED) return NULL;
    char *base = (char *)(((uintptr_t)m + huge - 1) & ~(uintptr_t)(huge - 1));
    if (base > m) munmap(m, (size_t)(base - m));
    if (m + res + huge > base + res) munmap(base + res, (size_t)(m + res + huge - (base + res)));
#if defined(__linux__) && defined(MADV_HUGEPAGE)
    madvise(base, res, MADV_HUGEPAGE);
#endif
    return base;
}
static int vm_os_commit(char *at, size_t n) {
    (void)at;
    (void)n;
    return 1;
}
static void vm_os_release(char *base, size_t res) { munmap(base, res); }
#ifdef __linux__
/* (declared here: the runtime is built without _GNU_SOURCE, see memmem) */
extern void *mremap(void *old, size_t old_size, size_t new_size, int flags, ...);
#define VM_MREMAP_MAYMOVE 1
#define VM_MREMAP_FIXED 2
/* The reservation at base (res bytes) moved, pages and all, to a new one of
 * to_res bytes (a multiple of 2 MB) on a 2 MB boundary; NULL when it could
 * not be (left as it was). */
static char *vm_os_move(char *base, size_t res, size_t to_res) {
    char *to = vm_os_reserve(to_res);
    if (!to) return NULL;
    char *q = (char *)mremap(base, res, to_res, VM_MREMAP_MAYMOVE | VM_MREMAP_FIXED, to);
    if (q != to) {
        munmap(to, to_res);
        return NULL;
    }
#if defined(MADV_HUGEPAGE)
    madvise(q, to_res, MADV_HUGEPAGE);
#endif
    return q;
}
#endif
#endif
#define VM_MIN ((size_t)1 << 20)
#define VM_GRAIN ((size_t)64 << 10)
/* base: the block (its header); reserved, committed: bytes from base;
 * map: where its mapping starts (base less its colour, vm_colour) */
typedef struct {
    char *base;
    size_t reserved, committed;
    char *map;
} vm_block;
static vm_block *g_vm;
static int g_vm_n, g_vm_cap;
static int32_t g_vm_lock;
static void vm_lock(void) {
    while (__atomic_exchange_n(&g_vm_lock, 1, __ATOMIC_ACQUIRE))
        while (__atomic_load_n(&g_vm_lock, __ATOMIC_RELAXED)) vm_pause();
}
static void vm_unlock(void) { __atomic_store_n(&g_vm_lock, 0, __ATOMIC_RELEASE); }
static size_t vm_round(size_t n) { return (n + VM_GRAIN - 1) & ~(VM_GRAIN - 1); }
/* Where in its first 4 KB a new block of its own starts (Linux, macOS): a
 * multiple of 64 bytes, another for each block. On 2 MB boundaries all,
 * two big lists read and written together (a parallel sort's chunks) used
 * the same cache sets: `sort` on all cores +15%, its misses +20%. */
static size_t vm_colour(void) {
#ifdef _WIN32
    return 0;
#else
    static uint32_t k;
    uint32_t n = __atomic_fetch_add(&k, 1, __ATOMIC_RELAXED);
    return (size_t)64 * (1 + (n * 29u) % 63u);
#endif
}
/* a block's whole mapping given back */
static void vm_drop(vm_block b) { vm_os_release(b.map, b.reserved + (size_t)(b.base - b.map)); }
/* (under the lock) the index of p's block, or -1 */
static int vm_find(const void *p) {
    for (int i = 0; i < g_vm_n; i++)
        if (g_vm[i].base == (const char *)p) return i;
    return -1;
}
/* Whether p may be a block of its own, tested without the lock: there are
 * some, and on Linux and macOS each starts on a 2 MB boundary (a split-off
 * part too, big_trim), which malloc's blocks seldom do. Every block past
 * the pools is freed through big_free: without this, a list of a few
 * kilobytes made and freed each step took the lock and read the list of
 * blocks (`levenshtein` +1.4% instructions, `chacha20` +4.5%). */
static inline int vm_maybe(const void *p) {
    if (__atomic_load_n(&g_vm_n, __ATOMIC_RELAXED) == 0) return 0;
#ifdef _WIN32
    (void)p;
    return 1;
#else
    /* (a block's colour: within the first 4 KB past a 2 MB boundary, a
     * multiple of 64) */
    uintptr_t a = (uintptr_t)p;
    return (a & (((uintptr_t)2 << 20) - 1)) < 4096 && (a & 63) == 0;
#endif
}
/* Reservations let go, kept (their pages committed) for the next block
 * that fits: a list of megabytes made again each round (`qoi` decodes
 * into a fresh 6 MB list five times) would otherwise have every page
 * committed and zeroed by the system anew, ~0.4 ms a megabyte on GitHub's
 * Windows machines, where reading them again costs a tenth of that. Two
 * at most, of VM_KEEP bytes committed or less; the larger kept. (Linux and
 * macOS too: there a page let go and touched again is a fault and a page
 * zeroed each time, a third of `qoi`'s time on Linux) */
#define VM_KEEPS 2
#define VM_KEEP ((size_t)64 << 20)
static vm_block g_vm_keep[VM_KEEPS];
/* (under the lock) a kept reservation holding n bytes, taken: the one with
 * the most committed, so the least is committed anew; base NULL if none */
static vm_block vm_keep_take(size_t n) {
    int best = -1;
    for (int k = 0; k < VM_KEEPS; k++)
        if (g_vm_keep[k].base && g_vm_keep[k].reserved >= n && (best < 0 || g_vm_keep[k].committed > g_vm_keep[best].committed)) best = k;
    vm_block b = {NULL, 0, 0, NULL};
    if (best >= 0) {
        b = g_vm_keep[best];
        g_vm_keep[best].base = NULL;
    }
    return b;
}
static void *vm_new(size_t n) {
    vm_lock();
    vm_block kept = vm_keep_take(n);
    vm_unlock();
    if (kept.base) {
        size_t com = vm_round(n);
        if (com > kept.reserved) com = kept.reserved;
        if (com > kept.committed) {
            if (vm_os_commit(kept.base + kept.committed, com - kept.committed)) kept.committed = com;
            else {
                vm_drop(kept);
                kept.base = NULL;
            }
        }
    }
    if (kept.base) {
        vm_lock();
        if (g_vm_n < g_vm_cap) {
            g_vm[g_vm_n++] = kept;
            vm_unlock();
            return kept.base;
        }
        vm_unlock();
        vm_drop(kept);
    }
#ifdef _WIN32
    size_t res = vm_round(n > (SIZE_MAX / 4) ? n : n * 4);
    if (res < ((size_t)64 << 20)) res = (size_t)64 << 20;
#else
    /* (Linux, macOS: address space costs nothing until touched, so 16
     * times over, 256 MB at least: a list grown to hundreds of megabytes
     * by concat stays in place, where past its reservation it was copied
     * into the next, `rangemin`'s table +5% instructions) */
    size_t res = vm_round(n > (SIZE_MAX / 16) ? n : n * 16);
    if (res < ((size_t)256 << 20)) res = (size_t)256 << 20;
#endif
    char *map = vm_os_reserve(res);
    if (!map) return NULL;
    size_t off = vm_colour();
    char *base = map + off;
    size_t com = vm_round(n);
    if (!vm_os_commit(map, com + off)) {
        vm_os_release(map, res);
        return NULL;
    }
    vm_lock();
    if (g_vm_n == g_vm_cap) {
        int cap = g_vm_cap ? g_vm_cap * 2 : 64;
        vm_block *nb = (vm_block *)realloc(g_vm, sizeof(vm_block) * (size_t)cap);
        if (!nb) {
            vm_unlock();
            vm_os_release(map, res);
            return NULL;
        }
        g_vm = nb;
        g_vm_cap = cap;
    }
    g_vm[g_vm_n++] = (vm_block){base, res - off, com, map};
    vm_unlock();
    return base;
}
/* A fresh block of a few megabytes comes from malloc: a list made at its
 * full size and dropped again (a new grid each step) is served from the
 * heap's freed pages, where a reservation of its own would fault every page
 * anew each time. Past VM_FRESH the heap maps and unmaps the block itself
 * anyway, so it gets a reservation, with room to grow in place. */
#define VM_FRESH ((size_t)16 << 20)
#ifdef _WIN32
static __attribute__((noinline)) void *big_malloc_vm(size_t n) {
    void *p = vm_new(n);
    return p ? p : malloc(n);
}
#endif
/* (vm_new kept out of line: big_malloc inlined into grow_owned made it too
 * big to take spare_with_room in, a call more at each growth of a short
 * list, `levenshtein` +1.4% instructions) */
/* (on Linux and macOS a block made at its full size stays malloc's at any
 * size, as before: a list of tens of megabytes filled at once by the
 * cores, `sort`'s 80 MB, ran 20% slower on all cores in a reservation of
 * its own; only a list grown past a megabyte gets one) */
static __attribute__((noinline)) void *big_malloc(size_t n) {
#ifdef _WIN32
    return n >= VM_FRESH ? big_malloc_vm(n) : malloc(n);
#else
    return malloc(n);
#endif
}
/* A reservation let go: kept in an empty place, or in place of a smaller
 * one (not by the memory check, which wants every block freed), else given
 * back to the system. */
static void vm_let_go(vm_block b) {
#ifndef MIM_MEMCHECK
    if (b.committed <= VM_KEEP) {
        vm_lock();
        int at = -1;
        for (int k = 0; k < VM_KEEPS; k++)
            if (!g_vm_keep[k].base) {
                at = k;
                break;
            }
        if (at < 0)
            for (int k = 0; k < VM_KEEPS; k++)
                if (g_vm_keep[k].committed < b.committed && (at < 0 || g_vm_keep[k].committed < g_vm_keep[at].committed)) at = k;
        if (at >= 0) {
            vm_block out = g_vm_keep[at];
            g_vm_keep[at] = b;
            vm_unlock();
            if (out.base) vm_drop(out);
            return;
        }
        vm_unlock();
    }
#endif
    vm_drop(b);
}
/* (big_malloc, big_free, big_usable and big_realloc are never inlined: the
 * code calling them is as it was when they were malloc, free,
 * malloc_usable_size and realloc on Linux and macOS, one call; inlined, the
 * list code around them changed size and register use, and `expr`,
 * `levenshtein` and `csv` ran 0.7–1.4% more instructions) */
static __attribute__((noinline)) void big_free_vm(void *p) {
    vm_lock();
    int i = vm_find(p);
    if (i >= 0) {
        vm_block b = g_vm[i];
        g_vm[i] = g_vm[--g_vm_n];
        vm_unlock();
        vm_let_go(b);
        return;
    }
    vm_unlock();
    free(p);
}
static __attribute__((noinline)) void big_free(void *p) {
    if (!p) return;
    if (!vm_maybe(p)) {
        free(p);
        return;
    }
    big_free_vm(p);
}
/* A block of its own now holding `used` bytes for good (a list made in it
 * in place, which lives on), with far more touched past them: a block kept
 * from an earlier list of megabytes (a round's 6 MB of pixels), taken by a
 * list that stayed small. Those pages would be held with it, and the next
 * big list would have every page given and zeroed again. On Linux and
 * macOS, where a mapping's pages can be let go apart, the part past `used`
 * (from a 2 MB boundary, a megabyte touched or more) becomes a block of its
 * own, let go at once (so kept); on Windows, whose reservations go back
 * whole, that is not done. The bytes p has then; 0 when nothing was split. */
static size_t big_trim(void *p, size_t used) {
#ifdef _WIN32
    (void)p;
    (void)used;
    return 0;
#else
    const uintptr_t huge = (uintptr_t)2 << 20;
    size_t off = vm_colour();
    vm_lock();
    int i = vm_find(p);
    if (i < 0) {
        vm_unlock();
        return 0;
    }
    vm_block b = g_vm[i];
    /* (the tail's mapping from the 2 MB boundary past `used`, its block
     * that far and its colour further) */
    char *cut = (char *)(((uintptr_t)b.base + used + huge - 1) & ~(huge - 1));
    char *tb = cut + off;
    if (tb >= b.base + b.committed || (size_t)(b.base + b.committed - tb) < VM_MIN) {
        vm_unlock();
        return 0;
    }
    vm_block tail = {tb, (size_t)(b.base + b.reserved - tb), (size_t)(b.base + b.committed - tb), cut};
    size_t head = (size_t)(cut - b.base);
    g_vm[i].reserved = head;
    g_vm[i].committed = head;
    vm_unlock();
    vm_let_go(tail);
    return head;
#endif
}
#ifdef _WIN32
/* Whether p is a block of its own with far more committed than `used` (see
 * big_trim): where it cannot be split, a list that stays should not be made
 * in it. */
static int big_oversized(void *p, size_t used) {
    vm_lock();
    int i = vm_find(p);
    int r = i >= 0 && g_vm[i].committed > 2 * used + VM_MIN;
    vm_unlock();
    return r;
}
#endif
/* the bytes p may use without growing */
static __attribute__((noinline)) size_t big_usable_vm(void *p) {
    vm_lock();
    int i = vm_find(p);
    size_t n = i >= 0 ? g_vm[i].committed : 0;
    vm_unlock();
    return i >= 0 ? n : vm_msize(p);
}
static __attribute__((noinline)) size_t big_usable(void *p) { return vm_maybe(p) ? big_usable_vm(p) : vm_msize(p); }
static __attribute__((noinline)) void *big_realloc_vm(void *p, size_t n) {
    vm_lock();
    int i = vm_maybe(p) ? vm_find(p) : -1;
    if (i >= 0) {
        vm_block b = g_vm[i];
        if (n <= b.committed) {
            vm_unlock();
            return p;
        }
        if (n <= b.reserved) {
            size_t com = vm_round(n);
            if (com > b.reserved) com = b.reserved;
            if (vm_os_commit(b.base + b.committed, com - b.committed)) {
                g_vm[i].committed = com;
                vm_unlock();
                return p;
            }
        }
#ifdef __linux__
        /* past its reservation, on Linux: the mapping moved whole to a
         * reservation four times the size, its pages not copied (a table
         * grown by concat to 160 MB copied its first 64 MB into the next
         * reservation, and so on: `rangemin`) */
        if (n <= SIZE_MAX / 8) {
            const size_t huge = (size_t)2 << 20;
            size_t res = (vm_round(n * 4) + huge - 1) & ~(huge - 1);
            size_t off = (size_t)(b.base - b.map);
            char *q = vm_os_move(b.map, b.reserved + off, res);
            if (q) {
                g_vm[i] = (vm_block){q + off, res - off, vm_round(n), q};
                vm_unlock();
                return q + off;
            }
        }
#endif
        vm_unlock();
        /* past its reservation: a new block, the old one copied and freed */
        void *q = vm_new(n);
        if (!q) q = malloc(n);
        if (!q) return NULL;
        memcpy(q, p, b.committed < n ? b.committed : n);
        big_free(p);
        return q;
    }
    vm_unlock();
    if (n >= VM_MIN) {
        size_t old = vm_msize(p);
        void *q = vm_new(n);
        if (q) {
            memcpy(q, p, old < n ? old : n);
            free(p);
            return q;
        }
    }
    return realloc(p, n);
}
static __attribute__((noinline)) void *big_realloc(void *p, size_t n) {
    if (!p) return big_malloc(n);
    if (n < VM_MIN && !vm_maybe(p)) return realloc(p, n);
    return big_realloc_vm(p, n);
}
#else
#define big_malloc malloc
#define big_free free
#define big_realloc realloc
#endif

/* A block of megabytes on Linux: backed by 2 MB pages where the system
 * allows it (transparent huge pages, `madvise` mode): its first touch
 * faults once per 2 MB instead of once per 4 KB, each fault zeroing a page
 * (a program keeping lists of tens of megabytes spent as long in the
 * kernel as in its own code). From 2 MB, the block's whole mapping marked,
 * from the 2 MB boundary at or below its start, as glibc's own
 * `glibc.malloc.hugetlb=1` does: only the 2 MB parts the mapping holds
 * whole are given 2 MB pages, so marking past the block costs nothing,
 * and a mapping marked alike next to it may join it (qoi's encoded bytes
 * of 1.5 to 3 MB and pixels grown 2, 4, 8 MB a round were all under the
 * old 4 MB mark or only partly marked: 7,300 faults, 14 of 31 ms). */
void mim_big_pages(void *p, size_t n) {
#if defined(__linux__) && defined(MADV_HUGEPAGE)
    if (n < ((size_t)2 << 20)) return;
    uintptr_t lo = (uintptr_t)p & ~(uintptr_t)((2u << 20) - 1);
    uintptr_t hi = (uintptr_t)p + n;
    madvise((void *)lo, hi - lo, MADV_HUGEPAGE);
#else
    (void)p;
    (void)n;
#endif
}

/* Loops' spare lists: while a loop over a state holding lists runs on this
 * thread (the compiled code opens and closes it), a list of numbers too big
 * for the free lists, freed in it, is kept (two at most) for the next list
 * of its kind and about its size made in the same loop: a step making its
 * row from the last one (`evolve(n, s => { s with row: ⍳ (≢ s.row) ¨ … })`)
 * writes into the row the step before let go, two rows in turn, as C keeps
 * them; the loop's steady state makes nothing. */
#define SPARES 2
typedef struct {
    mim_val *v;
    size_t bytes;
    int32_t depth;
} spare_t;
static __thread int32_t t_loop_depth;
static __thread spare_t t_spare[SPARES];

/* (opening and closing free nothing, so the compiled code around a loop
 * stays `nofree` and its reads may still leave loops: spares left by a loop
 * that ended are freed by the next big block made or freed outside loops) */
void mim_loop_open(void) { t_loop_depth++; }

void mim_loop_close(void) {
    if (t_loop_depth > 0) t_loop_depth--;
}

/* the spares smaller than this freed */
static void spares_drop_below(size_t bytes) {
    for (int k = 0; k < SPARES; k++)
        if (t_spare[k].v && t_spare[k].bytes < bytes) {
            big_free(t_spare[k].v);
            t_spare[k].v = NULL;
        }
}

/* outside every loop: the spares left behind freed */
static void spares_drop(void) {
    for (int k = 0; k < SPARES; k++)
        if (t_spare[k].v) {
            big_free(t_spare[k].v);
            t_spare[k].v = NULL;
        }
}

/* a spare of this size (up to twice it), from the loop running: taken */
static inline mim_val *spare_take(size_t bytes) {
    for (int k = 0; k < SPARES; k++) {
        spare_t *s = &t_spare[k];
        if (s->v && s->bytes >= bytes && s->bytes / 2 <= bytes) {
            mim_val *v = s->v;
            s->v = NULL;
            return v;
        }
    }
    return NULL;
}

/* a big list of numbers freed in a loop: kept when a slot is free */
static inline int spare_keep(mim_val *v, size_t bytes) {
#ifdef MIM_MEMCHECK
    /* (the memory check frees everything, to catch a late read) */
    (void)v;
    (void)bytes;
    return 0;
#endif
    if (t_loop_depth <= 0 || v->rank != 1) return 0;
#if defined(__linux__) && defined(__GLIBC__)
    /* a block glibc mapped on its own (16 bytes into a page) is let go:
     * freeing it raises glibc's threshold for mapping, so the next rows come
     * from its heap; kept, two such rows sit at the same place in their pages
     * and a step's reads of one wait on its writes to the other (x86's 4 KB
     * aliasing: lcs 14% slower on Linux) */
    if (((uintptr_t)v & 4095) == 16) return 0;
#endif
    for (int k = 0; k < SPARES; k++) {
        spare_t *s = &t_spare[k];
        if (!s->v) {
            s->v = v;
            s->bytes = bytes;
            s->depth = t_loop_depth;
            return 1;
        }
    }
    return 0;
}

/* The header of a block just taken, counted live. */
static inline mim_val *alloc_init(heap_state *h, mim_val *v, int dtype, int rank, int64_t len, size_t bytes) {
    v->rc = 1;
    v->dtype = dtype;
    v->rank = rank;
    v->len = len;
    v->desc = NULL;
    if (elsize(dtype) == 1) ((char *)v->data)[bytes - 1] = 0;
    padded_count *lc = live_of(h);
    __atomic_store_n(&lc->n, lc->n + 1, __ATOMIC_RELAXED);
    if (__builtin_expect(mim_prof_on, 0)) {
        __atomic_store_n(&lc->bytes, lc->bytes + (int64_t)bytes, __ATOMIC_RELAXED);
        __atomic_store_n(&lc->allocs, lc->allocs + 1, __ATOMIC_RELAXED);
    }
    return v;
}

/* Everything but a block from a non-empty free list: refilling a list, a
 * loop's spares, the system's heap (kept out of alloc, so alloc's usual way
 * saves no registers and makes no call: text programs make a value for
 * every word or field, and alloc was a sixth of their time on Linux) */
static __attribute__((noinline)) mim_val *alloc_slow(int dtype, int rank, int64_t len) {
    size_t bytes = payload_bytes(dtype, len);
    heap_state *h = &t_heap;
    int c = class_of(dtype, bytes);
    mim_val *v = NULL;
    if (c >= SIZE_CLASSES) {
        if (t_loop_depth > 0) {
            v = spare_take(bytes);
            /* a spare too small for the lists this loop makes now (they
             * grow a little each step, as catalan's) is let go, not held:
             * held, it kept the system's heap from growing a list in place */
            if (!v) spares_drop_below(bytes);
        } else if (t_spare[0].v || t_spare[1].v) spares_drop();
    }
#ifdef MIM_COUNT_RC
    if (!v && t_in_step && !t_first) __atomic_fetch_add(&g_step_made, 1, __ATOMIC_RELAXED);
#endif
    if (v) {
    } else if (c < SIZE_CLASSES) {
        if (!h->free[c]) refill(h, c);
        v = h->free[c];
        h->free[c] = *(mim_val **)v;
        h->free_len[c]--;
    } else {
        v = (mim_val *)big_malloc(sizeof(mim_val) + bytes);
        if (!v) mim_panic("out of memory");
        mim_big_pages(v, sizeof(mim_val) + bytes);
    }
    return alloc_init(h, v, dtype, rank, len, bytes);
}

/* (always inlined: its usual way is a few instructions, and with 24 size
 * classes clang stopped inlining it into mim_str and the like, a call for
 * every value made: url, http_parse and csv 4-8% more instructions) */
static inline __attribute__((always_inline)) mim_val *alloc(int dtype, int rank, int64_t len) {
#ifndef MIM_COUNT_RC
    size_t bytes = payload_bytes(dtype, len);
    int c = class_of(dtype, bytes);
    if (__builtin_expect(c < SIZE_CLASSES, 1)) {
        heap_state *h = &t_heap;
        mim_val *v = h->free[c];
        if (__builtin_expect(v != NULL, 1)) {
            h->free[c] = *(mim_val **)v;
            h->free_len[c]--;
            return alloc_init(h, v, dtype, rank, len, bytes);
        }
    }
#endif
    return alloc_slow(dtype, rank, len);
}

void mim_release(mim_val *v);

static void map_dealloc_meta(mim_val *m); /* (a map's own release: mimic_std.c) */
static mim_val *map_key_box(const mim_val *m, int64_t e); /* owned */
static mim_val *map_val_box(const mim_val *m, int64_t e); /* owned */
static int64_t map_ent(const mim_val *m, int64_t i); /* the i-th entry in order */

static void dealloc_in(heap_state *h, mim_val *v);

/* MIMIC_COUNT_RC=1 builds count every reference-count operation (the
 * compiled code's inline release tells mim_rc_inline_free) and print the
 * totals at exit: how the ownership analysis is measured. Other builds: nothing. */
#ifdef MIM_COUNT_RC
static int64_t g_rc_retains, g_rc_releases, g_rc_frees;
#define RC_COUNT(c) __atomic_fetch_add(&(c), 1, __ATOMIC_RELAXED)
/* the compiled code's own release of a value held once (its fast path) */
void mim_rc_inline_free(void) {
    RC_COUNT(g_rc_releases);
    RC_COUNT(g_rc_frees);
}
static void rc_report(void) {
    fprintf(stderr, "mimic: reference counts: %lld retains, %lld releases, %lld values freed\n", (long long)__atomic_load_n(&g_rc_retains, __ATOMIC_RELAXED),
            (long long)__atomic_load_n(&g_rc_releases, __ATOMIC_RELAXED), (long long)__atomic_load_n(&g_rc_frees, __ATOMIC_RELAXED));
    fprintf(stderr, "mimic: loop steps: %lld steps, %lld values made in them (past each loop's first step)\n", (long long)__atomic_load_n(&g_loop_steps, __ATOMIC_RELAXED),
            (long long)__atomic_load_n(&g_step_made, __ATOMIC_RELAXED));
}
#else
#define RC_COUNT(c) ((void)0)
#endif

/* Drop one reference (h: this thread's heap). The only reference: no other
 * thread can see the value, so no atomic update. */
static inline void release_in(heap_state *h, mim_val *v) {
    if (!v) return;
    MEMCHECK(v, "released");
    RC_COUNT(g_rc_releases);
    int64_t rc = __atomic_load_n(&v->rc, __ATOMIC_ACQUIRE);
    if (rc == 1) dealloc_in(h, v);
    else if (rc < MIM_IMMORTAL && __atomic_sub_fetch(&v->rc, 1, __ATOMIC_ACQ_REL) == 0) dealloc_in(h, v);
}

static inline int holds_values(int dt) { return dt == MIM_BOXED || dt == MIM_OBJ || dt == MIM_FN || dt == MIM_MAP || dt == MIM_RECS; }

/* Drop a reference: 1 when it was the last. */
static inline int drop_ref(mim_val *v) {
    if (!v) return 0;
    MEMCHECK(v, "released");
    RC_COUNT(g_rc_releases);
    int64_t rc = __atomic_load_n(&v->rc, __ATOMIC_ACQUIRE);
    return rc == 1 || (rc < MIM_IMMORTAL && __atomic_sub_fetch(&v->rc, 1, __ATOMIC_ACQ_REL) == 0);
}

/* Give one value's block back (what it holds is released already). Never
 * inlined (as it was not: a map's release in it made it look small enough
 * to inline into the release walk, which lists and records then paid for) */
static __attribute__((noinline)) void free_block_slow(heap_state *h, mim_val *v) {
    int dt = v->dtype;
    if (dt == MIM_MAP) map_dealloc_meta(v);
    if (v->rank >= 2 && dt != MIM_MAP) free((void *)v->desc); /* the shape of a matrix */
    size_t bytes = payload_bytes(dt, v->len);
    /* a list or text that knows its room (grown into a block of its own, or
     * shrunk past its pool's edge, mim_shrink_own): freed by that room, not
     * by its length. (By its length, a stack popped back to empty gave its
     * 64-byte block to the 16-byte pool, and every stack after took a fresh
     * block from new memory: brackets' checks) */
    if (__builtin_expect(v->desc != NULL, 0) && v->rank == 1 && dt != MIM_MAP && dt != MIM_OBJ && dt != MIM_FN && dt != MIM_RECS && (size_t)(uintptr_t)v->desc > bytes) bytes = (size_t)(uintptr_t)v->desc;
    padded_count *lc = live_of(h);
    __atomic_store_n(&lc->n, lc->n - 1, __ATOMIC_RELAXED);
#ifdef MIM_MEMCHECK
    /* kept, marked, a while; what comes back is an older one to free now */
    v = memcheck_hold(v, bytes, &bytes, &dt);
    if (!v) return;
#endif
    int c = class_of(dt, bytes);
    if (c < SIZE_CLASSES) {
        if (h->free_len[c] >= FREE_LIST_CAP) pool_give(h, c);
        *(mim_val **)v = h->free[c];
        h->free[c] = v;
        h->free_len[c]++;
    } else if (!spare_keep(v, bytes)) {
        if (t_loop_depth <= 0 && (t_spare[0].v || t_spare[1].v)) spares_drop();
        big_free(v);
    }
}

/* A block of a free list's size given back to it, the rest by
 * free_block_slow (kept out, so this one saves no registers and makes no
 * call). */
static __attribute__((noinline)) void free_block(heap_state *h, mim_val *v) {
#ifndef MIM_MEMCHECK
    int dt = v->dtype;
    /* (a record's or closure's desc is its shape, not a room: those too) */
    if (__builtin_expect(v->rank < 2 && dt != MIM_MAP && (v->desc == NULL || dt == MIM_OBJ || dt == MIM_FN || dt == MIM_RECS), 1)) {
        int c = class_of(dt, payload_bytes(dt, v->len));
        if (__builtin_expect(c < SIZE_CLASSES && h->free_len[c] < FREE_LIST_CAP, 1)) {
            padded_count *lc = live_of(h);
            __atomic_store_n(&lc->n, lc->n - 1, __ATOMIC_RELAXED);
            *(mim_val **)v = h->free[c];
            h->free[c] = v;
            h->free_len[c]++;
            return;
        }
    }
#endif
    free_block_slow(h, v);
}

static void release_all(mim_val **items, int64_t n);

typedef struct {
    mim_fj_task task;
    int64_t n;
    mim_val *items[];
} release_job;

static void release_task(void *c) {
    release_job *j = (release_job *)c;
    release_all(j->items, j->n);
}

/* The handles among the fields of records stored flat (MIM_RECS) released
 * (each through its own release: a list of records nested in a record of
 * such a list is a level of the data, not of a chain). */
static __attribute__((noinline)) void recs_drop(mim_val *v) {
    const mim_desc *d = v->desc;
    int64_t nf = d ? d->nfields : 0;
    if (nf <= 0) return;
    uint64_t raw = d->raw;
    mim_val **hs = (mim_val **)v->data;
    for (int64_t i = 0, f = 0; i < v->len; i++, f = f + 1 == nf ? 0 : f + 1) {
        if (f < 64 && (raw >> f) & 1) continue; /* a number, not a handle */
        if (hs[i]) mim_release(hs[i]);
    }
}

/* Free values whose last reference is gone, and everything only they held:
 * depth-first with a stack of its own (any depth of nesting). A big release
 * (a large tree) shares its pending subtrees out to the fork-join pool. */
static void release_all(mim_val **items, int64_t n) {
    heap_state *h = &t_heap;
    mim_val *local[64];
    mim_val **st = local;
    int64_t cap = 64, top = 0;
    release_job *forked[32];
    int nf = 0, opened = 0;
    int64_t done = 0;
    for (int64_t i = 0; i < n; i++) {
        if (top == cap) {
            mim_val **ns = (mim_val **)malloc(sizeof(mim_val *) * (size_t)cap * 2);
            if (!ns) mim_panic("out of memory");
            memcpy(ns, st, sizeof(mim_val *) * (size_t)top);
            if (st != local) free(st);
            st = ns;
            cap *= 2;
        }
        st[top++] = items[i];
    }
    while (top > 0) {
        mim_val *v = st[--top];
        mim_val **hs = (mim_val **)v->data;
        uint64_t raw = v->dtype == MIM_OBJ && v->desc ? v->desc->raw : 0;
        int64_t len = v->len;
        /* (records stored flat: their handles let go by recs_drop, none
         * walked here; the walk of every other value stays as it was, a
         * field counter in it cost `tree` 11% more instructions) */
        if (__builtin_expect(v->dtype == MIM_RECS, 0)) {
            recs_drop(v);
            len = 0;
        }
        for (int64_t i = 0; i < len; i++) {
            if (i < 64 && (raw >> i) & 1) continue; /* a number, not a handle */
            mim_val *c = hs[i];
            if (!drop_ref(c)) continue;
            if (!holds_values(c->dtype)) {
                free_block(h, c);
                continue;
            }
            if (top == cap) {
                mim_val **ns = (mim_val **)malloc(sizeof(mim_val *) * (size_t)cap * 2);
                if (!ns) mim_panic("out of memory");
                memcpy(ns, st, sizeof(mim_val *) * (size_t)top);
                if (st != local) free(st);
                st = ns;
                cap *= 2;
            }
            st[top++] = c;
        }
        free_block(h, v);
        /* big: the older half of the stack (the larger subtrees) to the pool */
        if ((++done & 0xFFFF) == 0 && top >= 2 && nf < 32) {
            if (!t_fj_q && !opened && __atomic_load_n(&mim_fj_open, __ATOMIC_RELAXED) && mim_fj_enter()) opened = 1;
            if (t_fj_q) {
                int64_t k = top / 2;
                release_job *j = (release_job *)malloc(sizeof(release_job) + sizeof(mim_val *) * (size_t)k);
                if (j) {
                    j->n = k;
                    memcpy(j->items, st, sizeof(mim_val *) * (size_t)k);
                    memmove(st, st + k, sizeof(mim_val *) * (size_t)(top - k));
                    top -= k;
                    forked[nf++] = j;
                    mim_fj_fork(&j->task, release_task, j);
                }
            }
        }
    }
    while (nf > 0) {
        release_job *j = forked[--nf];
        mim_fj_join(&j->task);
        free(j);
    }
    if (opened) mim_fj_leave();
    if (st != local) free(st);
}

static void dealloc_in(heap_state *h, mim_val *v) {
    RC_COUNT(g_rc_frees);
    if (holds_values(v->dtype)) release_all(&v, 1);
    else free_block(h, v);
}

static void dealloc(mim_val *v) { dealloc_in(&t_heap, v); }

/* Give this thread's cached blocks to the shared pool (the thread ends). */
static void free_list_drain(void) {
    heap_state *h = &t_heap;
    for (int c = 0; c < SIZE_CLASSES; c++) {
        /* (the rest of its chunks too, so they are not lost with it) */
        while (t_carve[c] && t_carve[c] + sizeof(mim_val) + class_bytes[c] <= t_carve_end[c]) carve(h, c);
        pool_give(h, c);
    }
}

/* `let xs: [i64 × 81] = …`, a sized list longer than registers hold: its
 * length, else the program stops naming the binding */
void mim_sized_len(mim_val *v, int64_t n, const char *what) {
    int64_t got = v ? v->len : 0;
    if (!v || v->rank != 1 || got != n) {
        char buf[256];
        snprintf(buf, sizeof buf, "%s: expected a list of %lld, found a list of %lld", what, (long long)n, (long long)got);
        mim_panic(buf);
    }
}

/* A fresh vector for a fused kernel's output. */
mim_val *mim_alloc_vec(int32_t dtype, int64_t n) { return alloc(dtype, 1, n); }

/* `x ⥊ [n]`, x a number or a truth value: n copies of it, stored in one
 * pass (the general reshape copied it element by element). `bits`: x's
 * eight bytes (an f64's as they are), a truth value's in its low byte. */
mim_val *mim_fill(int32_t dtype, int64_t n, int64_t bits) {
    if (n < 0) mim_panic("⥊ (reshape): negative dimension");
    mim_val *r = alloc(dtype, 1, n);
    if (elsize(dtype) == 8) {
        int64_t *d = (int64_t *)r->data;
        for (int64_t i = 0; i < n; i++) d[i] = bits;
    } else {
        memset(r->data, (int)(bits & 0xff), (size_t)n);
    }
    return r;
}

void mim_retain(mim_val *v) {
    MEMCHECK(v, "retained");
    if (v) RC_COUNT(g_rc_retains);
    if (v && __atomic_load_n(&v->rc, __ATOMIC_RELAXED) < MIM_IMMORTAL) __atomic_fetch_add(&v->rc, 1, __ATOMIC_RELAXED);
}

void mim_release(mim_val *v) {
    if (!v) return;
    MEMCHECK(v, "released");
    RC_COUNT(g_rc_releases);
    int64_t rc = __atomic_load_n(&v->rc, __ATOMIC_ACQUIRE);
    if (rc == 1 || (rc < MIM_IMMORTAL && __atomic_sub_fetch(&v->rc, 1, __ATOMIC_ACQ_REL) == 0)) dealloc_in(&t_heap, v);
}

/* Immortal values are never counted, refcounted or freed. */
static mim_val *immortal(mim_val *v) {
    __atomic_store_n(&live_slot()->n, live_slot()->n - 1, __ATOMIC_RELAXED);
    v->rc = MIM_IMMORTAL;
    return v;
}

#define SMALL_INT_MIN (-128)
#define SMALL_INT_MAX 1023
static mim_val *g_small_ints[SMALL_INT_MAX - SMALL_INT_MIN + 1];
static mim_val *g_true, *g_false;

static char **g_argv;
static int32_t g_argc;

static int g_rt_state = 0; /* 0 = not started, 1 = starting, 2 = ready */

#ifdef _WIN32
#include <fcntl.h>
#include <io.h>
/* The command line split as CommandLineToArgvW splits it (the program up
 * to its closing quote or first blank; then 2n backslashes and a quote are
 * n backslashes and a quote that opens or closes, 2n + 1 are n and a
 * literal quote, and three quotes in a row are a literal one), without
 * that function's shell32.dll: loading it, and what it loads, cost every
 * program milliseconds before main. */
static wchar_t **win_split_args(const wchar_t *s, int *argc) {
    size_t len = wcslen(s);
    wchar_t **av = (wchar_t **)malloc(sizeof(wchar_t *) * (len / 2 + 3));
    wchar_t *d = (wchar_t *)malloc(sizeof(wchar_t) * (len + 2));
    if (!av || !d) {
        free(av);
        free(d);
        return NULL;
    }
    int n = 0;
    av[n++] = d;
    if (*s == L'"') {
        s++;
        while (*s && *s != L'"') *d++ = *s++;
        if (*s) s++;
    } else {
        while (*s && *s != L' ' && *s != L'\t') *d++ = *s++;
    }
    *d++ = 0;
    for (;;) {
        while (*s == L' ' || *s == L'\t') s++;
        if (!*s) break;
        av[n++] = d;
        int q = 0;
        size_t bs = 0;
        while (*s && (q || (*s != L' ' && *s != L'\t'))) {
            if (*s == L'\\') {
                *d++ = *s++;
                bs++;
            } else if (*s == L'"') {
                if ((bs & 1) == 0) {
                    d -= bs / 2;
                    q++;
                } else {
                    d -= bs / 2 + 1;
                    *d++ = L'"';
                }
                s++;
                bs = 0;
                while (*s == L'"') {
                    if (++q == 3) {
                        *d++ = L'"';
                        q = 0;
                    }
                    s++;
                }
                if (q == 2) q = 0;
            } else {
                *d++ = *s++;
                bs = 0;
            }
        }
        *d++ = 0;
    }
    av[n] = NULL;
    *argc = n;
    return av;
}

/* Windows: bytes out as they are (no \n → \r\n), UTF-8 on the console, and
 * the arguments as UTF-8 (the C runtime's argv uses the local code page). */
static void win_start(int32_t *argc, char ***argv) {
    _setmode(_fileno(stdout), _O_BINARY);
    _setmode(_fileno(stderr), _O_BINARY);
    _setmode(_fileno(stdin), _O_BINARY);
    SetConsoleOutputCP(CP_UTF8);
    /* ANSI escape codes (colours, cursor moves) on the console, as on Unix */
    HANDLE out = GetStdHandle(STD_OUTPUT_HANDLE);
    DWORD mode;
    if (out != INVALID_HANDLE_VALUE && GetConsoleMode(out, &mode)) SetConsoleMode(out, mode | ENABLE_VIRTUAL_TERMINAL_PROCESSING);
    if (*argc <= 0) return;
    int n = 0;
    const wchar_t *line = GetCommandLineW();
    if (!line || !*line) return;
    wchar_t **w = win_split_args(line, &n);
    if (!w || n <= 0) return;
    char **a = (char **)calloc((size_t)n + 1, sizeof(char *));
    for (int i = 0; i < n; i++) {
        int len = WideCharToMultiByte(CP_UTF8, 0, w[i], -1, NULL, 0, NULL, NULL);
        a[i] = (char *)malloc(len > 0 ? (size_t)len : 1);
        if (len > 0) WideCharToMultiByte(CP_UTF8, 0, w[i], -1, a[i], len, NULL, NULL);
        else a[i][0] = 0;
    }
    free(w[0]);
    free(w);
    *argc = n;
    *argv = a;
}
#endif

#if !defined(_WIN32) && !defined(__wasi__)
#include <sys/resource.h>
/* As many open files as the system allows this process (macOS starts at
 * 256): a server or a client with thousands of connections needs them. */
static void raise_open_files(void) {
    struct rlimit r;
    if (getrlimit(RLIMIT_NOFILE, &r) != 0 || r.rlim_cur >= r.rlim_max) return;
    rlim_t want = r.rlim_max;
#ifdef __APPLE__
    if (want > 24576 || want == RLIM_INFINITY) want = 24576; /* OPEN_MAX rules on macOS */
#endif
    for (; want > r.rlim_cur; want /= 2) {
        struct rlimit n = {want, r.rlim_max};
        if (setrlimit(RLIMIT_NOFILE, &n) == 0) return;
    }
}
#endif

static void mim_crash_handlers(void); /* (mimic_own.c) */
static void mim_grow_stack(void);     /* (mimic_own.c) */

void mim_rt_init(int32_t argc, char **argv) {
    __atomic_store_n(&g_rt_state, 2, __ATOMIC_RELEASE);
    mim_crash_handlers();
    mim_grow_stack();
#ifdef MIM_COUNT_RC
    atexit(rc_report);
#endif
#if !defined(_WIN32) && !defined(__wasi__)
    raise_open_files();
#endif
#ifdef _WIN32
    win_start(&argc, &argv);
#endif
    g_argc = argc;
    g_argv = argv;
    for (int64_t i = SMALL_INT_MIN; i <= SMALL_INT_MAX; i++) {
        mim_val *v = immortal(alloc(MIM_I64, 0, 1));
        ((int64_t *)v->data)[0] = i;
        g_small_ints[i - SMALL_INT_MIN] = v;
    }
    g_true = immortal(alloc(MIM_BOOL, 0, 1));
    ((uint8_t *)g_true->data)[0] = 1;
    g_false = immortal(alloc(MIM_BOOL, 0, 1));
    ((uint8_t *)g_false->data)[0] = 0;
    const char *t = getenv("MIMIC_THREADS");
    const char *g = getenv("MIMIC_PAR_GRAIN");
#ifdef MIM_PROFILER
    /* (only in the runtime `mimic profile` builds: the sampler, its thread
     * and its file writing are in no other executable) */
    const char *prof = getenv("MIMIC_PROFILE");
    if (prof && *prof) prof_start(prof);
#else
    (void)prof_start;
#endif
    if (g && atoll(g) > 0) {
        g_grain = atoll(g);
        mim_grain = g_grain;
        g_grain_forced = 1;
    }
#if MIM_THREADS
    if (t && atoi(t) > 0) {
        g_nthreads = atoi(t);
    } else {
#ifdef _WIN32
        /* every processor group (GetSystemInfo stops at 64) */
        DWORD n = GetActiveProcessorCount(ALL_PROCESSOR_GROUPS);
        g_nthreads = n > 0 ? (int)n : 1;
#else
        long n = sysconf(_SC_NPROCESSORS_ONLN);
        g_nthreads = n > 0 ? (int)n : 1;
#endif
    }
    if (g_nthreads > 256) g_nthreads = 256;
    mim_threads = g_nthreads;
    if (g_nthreads > 1) {
        int lg = 0;
        while ((1 << lg) < g_nthreads) lg++;
        mim_fj_cut = lg + 6; /* ~64 tasks per thread */
        mim_fj_open = 1;
    }
#else
    (void)t;
    g_nthreads = 1;
#endif
}

/* Functions exported to C (`extern "C" fn`) may be the first Mimic code to
 * run, from a C program's main: start the runtime once, from any thread. */
void mim_rt_ensure(void) {
    if (__atomic_load_n(&g_rt_state, __ATOMIC_ACQUIRE) == 2) return;
    int expected = 0;
    if (__atomic_compare_exchange_n(&g_rt_state, &expected, 1, 0, __ATOMIC_ACQ_REL, __ATOMIC_ACQUIRE)) {
        mim_rt_init(0, NULL);
        return;
    }
    while (__atomic_load_n(&g_rt_state, __ATOMIC_ACQUIRE) != 2) {
    }
}

const char *mim_cstr(mim_val *v);

/* A string returned to C: a malloc'd copy the caller frees with free(). */
char *mim_cstr_dup(mim_val *v) {
    const char *s = mim_cstr(v);
    size_t n = strlen(s);
    char *d = malloc(n + 1);
    if (d) memcpy(d, s, n + 1);
    return d;
}

/* tasks started with ui::detach that are still running (nobody waits for
 * them): what they hold is alive at exit by design */
static int64_t g_detached_running = 0;

static void memo_release_all(void);

int32_t mim_rt_shutdown(int32_t leak_check) {
    fflush(stdout);
    memo_release_all(); /* rows kept for the next frame (mim_each_memo) */
    conv_memo_clear();
    if (__atomic_load_n(&g_detached_running, __ATOMIC_ACQUIRE) > 0) leak_check = 0;
    int64_t live = 0;
    for (int i = 0; i < MAX_SLOTS; i++) live += __atomic_load_n(&g_live_slots[i].n, __ATOMIC_ACQUIRE);
    if (leak_check && live != 0) {
        fprintf(stderr, "mimic: leak check failed: %lld array(s) still alive at exit\n", (long long)live);
        return 102;
    }
    int64_t nodes = 0;
    for (int i = 0; i < MAX_SLOTS; i++) nodes += __atomic_load_n(&g_live_slots[i].nodes, __ATOMIC_ACQUIRE);
    if (leak_check && nodes != 0) {
        fprintf(stderr, "mimic: leak check failed: %lld interaction-net node(s) still alive at exit\n", (long long)nodes);
        return 102;
    }
    return 0;
}

/* ==== element access ===================================================== */

static double getf(const mim_val *v, int64_t i) {
    if (__builtin_expect(v->dtype == MIM_F64, 1)) return ((double *)v->data)[i];
    switch (v->dtype) {
    case MIM_F64: return ((double *)v->data)[i];
    case MIM_I64: return (double)((int64_t *)v->data)[i];
    case MIM_F32: return (double)((float *)v->data)[i];
    case MIM_I32: return (double)((int32_t *)v->data)[i];
    case MIM_I8: return (double)((int8_t *)v->data)[i];
    case MIM_I16: return (double)((int16_t *)v->data)[i];
    case MIM_U16: return (double)((uint16_t *)v->data)[i];
    case MIM_U32: return (double)((uint32_t *)v->data)[i];
    case MIM_U64: return (double)((uint64_t *)v->data)[i];
    default: return (double)((uint8_t *)v->data)[i];
    }
}

/* (a u64 above 2^63 - 1 reads as its bit pattern, a negative i64: the
 * operations that differ for it look at the dtype) */
static int64_t geti(const mim_val *v, int64_t i) {
    /* (i64 first: the common case, ahead of the switch over every width) */
    if (__builtin_expect(v->dtype == MIM_I64, 1)) return ((int64_t *)v->data)[i];
    switch (v->dtype) {
    case MIM_F64: return (int64_t)((double *)v->data)[i];
    case MIM_I64: return ((int64_t *)v->data)[i];
    case MIM_F32: return (int64_t)((float *)v->data)[i];
    case MIM_I32: return ((int32_t *)v->data)[i];
    case MIM_I8: return ((int8_t *)v->data)[i];
    case MIM_I16: return ((int16_t *)v->data)[i];
    case MIM_U16: return ((uint16_t *)v->data)[i];
    case MIM_U32: return ((uint32_t *)v->data)[i];
    case MIM_U64: return (int64_t)((uint64_t *)v->data)[i];
    default: return (int64_t)((uint8_t *)v->data)[i];
    }
}

/* a float stored as an integer of dtype dt: truncated toward zero, wrapping
 * (a u64 takes values up to 2^64) */
static int64_t f2i_dt(int dt, double x) {
    if (dt == MIM_U64 && x >= 9223372036854775808.0) return (int64_t)(uint64_t)x;
    return (int64_t)x;
}

static void setf(mim_val *v, int64_t i, double x) {
    switch (v->dtype) {
    case MIM_F64: ((double *)v->data)[i] = x; break;
    case MIM_I64: ((int64_t *)v->data)[i] = (int64_t)x; break;
    case MIM_F32: ((float *)v->data)[i] = (float)x; break;
    case MIM_I32: ((int32_t *)v->data)[i] = (int32_t)(uint32_t)(int64_t)x; break;
    case MIM_I8: ((int8_t *)v->data)[i] = (int8_t)(uint8_t)(int64_t)x; break;
    case MIM_I16: ((int16_t *)v->data)[i] = (int16_t)(uint16_t)(int64_t)x; break;
    case MIM_U16: ((uint16_t *)v->data)[i] = (uint16_t)(int64_t)x; break;
    case MIM_U32: ((uint32_t *)v->data)[i] = (uint32_t)(int64_t)x; break;
    case MIM_U64: ((uint64_t *)v->data)[i] = (uint64_t)f2i_dt(MIM_U64, x); break;
    default: ((uint8_t *)v->data)[i] = (uint8_t)x; break;
    }
}

static void seti(mim_val *v, int64_t i, int64_t x) {
    if (__builtin_expect(v->dtype == MIM_I64, 1)) {
        ((int64_t *)v->data)[i] = x;
        return;
    }
    switch (v->dtype) {
    case MIM_F64: ((double *)v->data)[i] = (double)x; break;
    case MIM_I64: ((int64_t *)v->data)[i] = x; break;
    case MIM_F32: ((float *)v->data)[i] = (float)x; break;
    case MIM_I32: ((int32_t *)v->data)[i] = (int32_t)(uint32_t)x; break; /* wraps, as i32 arithmetic does */
    case MIM_BOOL: ((uint8_t *)v->data)[i] = x != 0; break;
    case MIM_I8: ((int8_t *)v->data)[i] = (int8_t)(uint8_t)x; break; /* (each wraps, as its arithmetic does) */
    case MIM_I16: ((int16_t *)v->data)[i] = (int16_t)(uint16_t)x; break;
    case MIM_U16: ((uint16_t *)v->data)[i] = (uint16_t)x; break;
    case MIM_U32: ((uint32_t *)v->data)[i] = (uint32_t)x; break;
    case MIM_U64: ((uint64_t *)v->data)[i] = (uint64_t)x; break;
    default: ((uint8_t *)v->data)[i] = (uint8_t)x; break;
    }
}

static void getc2(const mim_val *v, int64_t i, double *re, double *im);
mim_val *mim_complex(double re, double im);
mim_val *mim_complex64(double re, double im);
static void setc2(mim_val *v, int64_t i, double re, double im);

static const char *dtname(const mim_val *v) {
    static const char *s[] = {"i64", "f64", "bool", "char"};
    static const char *vs[] = {"[i64]", "[f64]", "[bool]", "str"};
    if (!v) return "()";
    MEMCHECK(v, "read");
    if (v->dtype == MIM_OBJ) return v->desc && v->desc->type_name ? v->desc->type_name : "record";
    if (v->dtype == MIM_BOXED) return "list";
    if (v->dtype == MIM_FN) return "function";
    if (v->dtype == MIM_MAP) return "map";
    if (v->dtype == MIM_U8) return v->rank == 0 ? "i64" : "[u8]";
    if (v->dtype == MIM_F32) return v->rank == 0 ? "f32" : "[f32]";
    if (v->dtype == MIM_I32) return v->rank == 0 ? "i32" : "[i32]";
    if (IS_NEWINT(v->dtype)) {
        static const char *ns[] = {"i8", "i16", "u16", "u32", "u64"};
        static const char *nv[] = {"[i8]", "[i16]", "[u16]", "[u32]", "[u64]"};
        return v->rank == 0 ? ns[v->dtype - MIM_I8] : nv[v->dtype - MIM_I8];
    }
    if (v->dtype == MIM_C128) return v->rank == 0 ? "c128" : "[c128]";
    if (v->dtype == MIM_C64) return v->rank == 0 ? "c64" : "[c64]";
    return v->rank == 0 ? s[v->dtype] : vs[v->dtype];
}

static void need(const mim_val *v, const char *what) {
    MEMCHECK(v, "read");
    if (!v) {
        char buf[160];
        snprintf(buf, sizeof buf, "%s: got unit value `()`", what);
        mim_panic(buf);
    }
}

/* ==== constructors ======================================================= */

mim_val *mim_int(int64_t x) {
    if (x >= SMALL_INT_MIN && x <= SMALL_INT_MAX && g_small_ints[0]) return g_small_ints[x - SMALL_INT_MIN];
    mim_val *v = alloc(MIM_I64, 0, 1);
    ((int64_t *)v->data)[0] = x;
    return v;
}

mim_val *mim_float(double x) {
    mim_val *v = alloc(MIM_F64, 0, 1);
    ((double *)v->data)[0] = x;
    return v;
}

mim_val *mim_float32(double x) {
    mim_val *v = alloc(MIM_F32, 0, 1);
    ((float *)v->data)[0] = (float)x;
    return v;
}

mim_val *mim_int32(int64_t x) {
    mim_val *v = alloc(MIM_I32, 0, 1);
    ((int32_t *)v->data)[0] = (int32_t)(uint32_t)x;
    return v;
}

/* an integer of dtype dt (i64, u8, i32 or a sized one), wrapped to it */
mim_val *mim_intk(int32_t dt, int64_t x) {
    if (dt == MIM_I64) return mim_int(x);
    mim_val *v = alloc(dt, 0, 1);
    seti(v, 0, x);
    return v;
}

/* The element type of an arithmetic result. Floats beat integers; between
 * two widths of the same kind, a list keeps its own type against a single
 * value (`[f32] * 0.5` is `[f32]`), else the wider wins. The type checker
 * (types.rs binary_ty) follows the same rules. */
static int cplx_dtype(int a, int ra, int b, int rb);
/* whether every value of integer dtype y is one of x */
static int holds_dt(int x, int y) {
    if (x == MIM_I64) return y != MIM_U64;
    int bx = dt_bits(x), by = dt_bits(y), ux = dt_unsigned(x), uy = dt_unsigned(y);
    if (ux) return uy && bx >= by;
    return uy ? bx > by : bx >= by;
}
/* two different sized integer types together: the one holding the other's
 * values, else the smallest signed type holding both (u16 and i16: i32; u32
 * and i32: i64); u64 with a signed type is u64, as in C */
static int join_ints(int a, int b) {
    if (holds_dt(a, b)) return a;
    if (holds_dt(b, a)) return b;
    int u = dt_unsigned(a) ? a : b;
    switch (dt_bits(u)) {
    case 8: return MIM_I16;
    case 16: return MIM_I32;
    case 32: return MIM_I64;
    default: return MIM_U64;
    }
}
static int arith_dtype(int a, int ra, int b, int rb) {
    if (__builtin_expect(IS_CPLX(a) || IS_CPLX(b), 0)) return cplx_dtype(a, ra, b, rb);
    int fa = IS_FLOAT(a), fb = IS_FLOAT(b);
    if (fa != fb) return fa ? a : b;
    if (fa) {
        if (a == b) return a;
        if ((ra == 0) != (rb == 0)) return ra ? a : b;
        return MIM_F64;
    }
    /* integers: i64 unless a sized one (i8 … i32, u16 … u64) is involved */
    int za = IS_SIZED(a), zb = IS_SIZED(b);
    if (!za && !zb) return MIM_I64;
    if (za && zb) {
        if (a == b) return a;
        if ((ra == 0) != (rb == 0)) return ra ? a : b; /* a list keeps its type */
        return join_ints(a, b);
    }
    int z = za ? a : b, o = za ? b : a, rz = za ? ra : rb, ro = za ? rb : ra;
    /* small values join it (a list of bytes is read as i64s); a u8 next to
     * an i8: i16, which holds both, unless the i8s are a list */
    if (o == MIM_BOOL || o == MIM_CHAR || (o == MIM_U8 && ro == 0)) return o == MIM_U8 && z == MIM_I8 && rz == 0 ? MIM_I16 : z;
    if ((rz == 0) != (ro == 0)) return rz ? z : MIM_I64;
    return z == MIM_U64 ? MIM_U64 : MIM_I64; /* (i64 and u64: u64, as in C) */
}

mim_val *mim_bool(int64_t x) {
    if (g_true) return x ? g_true : g_false;
    mim_val *v = alloc(MIM_BOOL, 0, 1);
    ((uint8_t *)v->data)[0] = x != 0;
    return v;
}

/* Literals: created once, immortal, cached in a compiler-emitted slot. */
static mim_val *publish(mim_val **slot, mim_val *v) {
    /* (a value already immortal, as a constant that is a literal list:
     * stored as it is, counted once) */
    if (__atomic_load_n(&v->rc, __ATOMIC_ACQUIRE) >= MIM_IMMORTAL) {
        mim_val *expected = NULL;
        if (!__atomic_compare_exchange_n(slot, &expected, v, 0, __ATOMIC_ACQ_REL, __ATOMIC_ACQUIRE)) return expected;
        return v;
    }
    v = immortal(v);
    mim_val *expected = NULL;
    if (!__atomic_compare_exchange_n(slot, &expected, v, 0, __ATOMIC_ACQ_REL, __ATOMIC_ACQUIRE)) {
        v->rc = 1; /* another thread won the race: an ordinary value again */
        __atomic_store_n(&live_slot()->n, live_slot()->n + 1, __ATOMIC_RELAXED);
        dealloc(v);
        return expected;
    }
    return v;
}

mim_val *mim_lit_int(mim_val **slot, int64_t x) {
    mim_val *v = __atomic_load_n(slot, __ATOMIC_ACQUIRE);
    if (v) return v;
    mim_val *n = alloc(MIM_I64, 0, 1);
    ((int64_t *)n->data)[0] = x;
    return publish(slot, n);
}

mim_val *mim_lit_float(mim_val **slot, double x) {
    mim_val *v = __atomic_load_n(slot, __ATOMIC_ACQUIRE);
    if (v) return v;
    mim_val *n = alloc(MIM_F64, 0, 1);
    ((double *)n->data)[0] = x;
    return publish(slot, n);
}

/* A variant without fields (None, Leaf, …): one immortal value, shared. */
mim_val *mim_lit_variant(mim_val **slot, const mim_desc *d) {
    mim_val *v = __atomic_load_n(slot, __ATOMIC_ACQUIRE);
    if (v) return v;
    mim_val *n = alloc(MIM_OBJ, 0, 0);
    n->desc = d;
    return publish(slot, n);
}

mim_val *mim_lit_str(mim_val **slot, const char *s, int64_t len) {
    mim_val *v = __atomic_load_n(slot, __ATOMIC_ACQUIRE);
    if (v) return v;
    mim_val *n = alloc(MIM_CHAR, 1, len);
    memcpy(n->data, s, (size_t)len);
    return publish(slot, n);
}

/* a list of literals, built once: v made immortal and cached in *slot
 * (or the one another thread published first) */
mim_val *mim_lit_list(mim_val **slot, mim_val *v) {
    return publish(slot, v);
}

mim_val *mim_str(const char *s, int64_t len) {
    mim_val *v = alloc(MIM_CHAR, 1, len);
    memcpy(v->data, s, (size_t)len);
    return v;
}

mim_val *mim_from_cstr(const char *s) {
    if (!s) return mim_str("", 0);
    return mim_str(s, (int64_t)strlen(s));
}

static int join_dtype(int a, int b) {
    if (a == b) return a;
    return arith_dtype(a, 0, b, 0);
}

static void retain_children(mim_val *v) {
    if (!IS_HANDLES(v)) return;
    mim_val **h = (mim_val **)v->data;
    uint64_t raw = v->dtype == MIM_OBJ && v->desc ? v->desc->raw : 0;
    for (int64_t i = 0; i < v->len; i++)
        if (!(i < 64 && (raw >> i) & 1)) mim_retain(h[i]);
}

/* ==== shapes (rank ≥ 2) ===================================================
 * Elements of every array are stored flat, in row-major order, so all the
 * elementwise kernels work unchanged. Arrays of rank ≥ 2 keep their
 * dimensions in a side table hung off `desc` (unused by plain arrays). */

#define SHAPE(v) ((int64_t *)(void *)(v)->desc)

/* dimension k of an array (rank ≥ 1) */
static int64_t dim_of(const mim_val *v, int k) { return v->rank >= 2 ? SHAPE(v)[k] : v->len; }

static void set_shape(mim_val *r, int rank, const int64_t *dims) {
    r->rank = rank;
    if (rank >= 2) {
        int64_t *s = (int64_t *)malloc(sizeof(int64_t) * (size_t)rank);
        if (!s) mim_panic("out of memory");
        memcpy(s, dims, sizeof(int64_t) * (size_t)rank);
        r->desc = (const mim_desc *)(void *)s;
    }
}

static mim_val *alloc_shaped(int dt, int rank, const int64_t *dims) {
    int64_t n = 1;
    for (int k = 0; k < rank; k++) n *= dims[k];
    mim_val *r = alloc(dt, rank < 2 ? rank : 1, n);
    if (rank >= 2) set_shape(r, rank, dims);
    return r;
}

/* a fresh array of dtype dt with the shape of src */
static mim_val *alloc_like(int dt, const mim_val *src) {
    if (src->rank < 2) return alloc(dt, src->rank, src->len);
    return alloc_shaped(dt, src->rank, SHAPE(src));
}

static int same_shape(const mim_val *a, const mim_val *b) {
    if (a->rank != b->rank) return 0;
    if (a->rank < 2) return a->len == b->len;
    return memcmp(SHAPE(a), SHAPE(b), sizeof(int64_t) * (size_t)a->rank) == 0;
}

static void fmt_shape(char *buf, size_t cap, const mim_val *v) {
    size_t o = (size_t)snprintf(buf, cap, "[");
    for (int k = 0; k < v->rank && o < cap; k++) o += (size_t)snprintf(buf + o, cap - o, k ? " %lld" : "%lld", (long long)dim_of(v, k));
    if (o < cap) snprintf(buf + o, cap - o, "]");
}

/* rows from..from+n of an array (the leading axis), keeping the other axes */
static mim_val *slice_rows(mim_val *a, int64_t from, int64_t n) {
    int64_t cell = a->len / (dim_of(a, 0) ? dim_of(a, 0) : 1);
    int64_t dims[16];
    for (int k = 0; k < a->rank; k++) dims[k] = dim_of(a, k);
    dims[0] = n;
    mim_val *r = alloc_shaped(a->dtype, a->rank, dims);
    size_t es = elsize(a->dtype);
    memcpy(r->data, (char *)a->data + (size_t)(from * cell) * es, (size_t)(n * cell) * es);
    retain_children(r);
    return r;
}

/* the cell at leading index i: rank r-1 */
static mim_val *cell_at(mim_val *a, int64_t i) {
    int64_t cell = a->len / dim_of(a, 0);
    mim_val *r = alloc_shaped(a->dtype, a->rank - 1, SHAPE(a) + 1);
    size_t es = elsize(a->dtype);
    memcpy(r->data, (char *)a->data + (size_t)(i * cell) * es, (size_t)cell * es);
    retain_children(r);
    return r;
}

mim_val *mim_array_lit(int64_t n, mim_val **elems) {
    if (n == 0) return alloc(MIM_I64, 1, 0);
    int dt = -1, boxed = 0;
    for (int64_t i = 0; i < n; i++) {
        need(elems[i], "array literal");
        if (elems[i]->rank != 0 || IS_HANDLES(elems[i])) boxed = 1;
        else dt = dt == -1 ? elems[i]->dtype : join_dtype(dt, elems[i]->dtype);
    }
    if (boxed) { /* strings, arrays, records: a vector of handles */
        mim_val *v = alloc(MIM_BOXED, 1, n);
        for (int64_t i = 0; i < n; i++) {
            mim_retain(elems[i]);
            ((mim_val **)v->data)[i] = elems[i];
        }
        return v;
    }
    mim_val *v = alloc(dt, 1, n);
    for (int64_t i = 0; i < n; i++) {
        if (IS_CPLX(dt)) {
            double re, im;
            getc2(elems[i], 0, &re, &im);
            setc2(v, i, re, im);
        } else if (IS_FLOAT(dt)) setf(v, i, getf(elems[i], 0));
        else seti(v, i, geti(elems[i], 0));
    }
    return v;
}

/* ==== elementwise operators ============================================== */

static int is_cmp(int op) { return op >= OP_EQ && op <= OP_OR; }

typedef struct {
    int op;
    const mim_val *a, *b;
    mim_val *r;
    int64_t sa, sb; /* 0 = broadcast scalar, 1 = vector */
    int f32;        /* a comparison of f32 numbers: compared as such */
    int it;         /* the sized integer type (i32, u16, …) the operands make together, else 0 */
} binop_ctx;

/* Fast typed loops (vectorisable) for the common same-dtype cases. */
#define ARITH_LOOP(T, OUT, EXPR)                                                                   \
    do {                                                                                           \
        const T *x = (const T *)c->a->data, *y = (const T *)c->b->data;                            \
        OUT *z = (OUT *)c->r->data;                                                                \
        if (c->sa && c->sb) for (int64_t i = lo; i < hi; i++) { T X = x[i], Y = y[i]; z[i] = (OUT)(EXPR); } \
        else if (c->sa) { T Y = y[0]; for (int64_t i = lo; i < hi; i++) { T X = x[i]; z[i] = (OUT)(EXPR); } } \
        else { T X = x[0]; for (int64_t i = lo; i < hi; i++) { T Y = y[i]; z[i] = (OUT)(EXPR); } } \
    } while (0)

static int binop_fast(binop_ctx *c, int64_t lo, int64_t hi) {
    int dt = c->a->dtype;
    if (dt != c->b->dtype) return 0;
    if (dt == MIM_F64) {
        switch (c->op) {
        case OP_ADD: ARITH_LOOP(double, double, X + Y); return 1;
        case OP_SUB: ARITH_LOOP(double, double, X - Y); return 1;
        case OP_MUL: ARITH_LOOP(double, double, X * Y); return 1;
        case OP_DIV: ARITH_LOOP(double, double, X / Y); return 1;
        case OP_LT: ARITH_LOOP(double, uint8_t, X < Y); return 1;
        case OP_GT: ARITH_LOOP(double, uint8_t, X > Y); return 1;
        case OP_EQ: ARITH_LOOP(double, uint8_t, X == Y); return 1;
        }
    } else if (dt == MIM_I64) {
        switch (c->op) {
        case OP_ADD: ARITH_LOOP(int64_t, int64_t, (int64_t)((uint64_t)X + (uint64_t)Y)); return 1;
        case OP_SUB: ARITH_LOOP(int64_t, int64_t, (int64_t)((uint64_t)X - (uint64_t)Y)); return 1;
        case OP_MUL: ARITH_LOOP(int64_t, int64_t, (int64_t)((uint64_t)X * (uint64_t)Y)); return 1;
        case OP_LT: ARITH_LOOP(int64_t, uint8_t, X < Y); return 1;
        case OP_GT: ARITH_LOOP(int64_t, uint8_t, X > Y); return 1;
        case OP_EQ: ARITH_LOOP(int64_t, uint8_t, X == Y); return 1;
        case OP_BAND: ARITH_LOOP(int64_t, int64_t, X & Y); return 1;
        case OP_BOR: ARITH_LOOP(int64_t, int64_t, X | Y); return 1;
        case OP_BXOR: ARITH_LOOP(int64_t, int64_t, X ^ Y); return 1;
        case OP_SHL: ARITH_LOOP(int64_t, int64_t, SHL64(X, Y)); return 1;
        case OP_SHR: ARITH_LOOP(int64_t, int64_t, SHR64(X, Y)); return 1;
        case OP_USHR: ARITH_LOOP(int64_t, int64_t, USHR64(X, Y)); return 1;
        }
    }
    return 0;
}

/* the operations of two u64 that differ from an i64's (division, order,
 * shifting right): done unsigned into r[i]; 0 for the others */
static int sized_u64(mim_val *r, int64_t i, int op, uint64_t x, uint64_t y) {
    switch (op) {
    case OP_IDIV:
        if (y == 0) mim_panic("integer division by zero");
        seti(r, i, (int64_t)(x / y));
        return 1;
    case OP_MOD:
        if (y == 0) mim_panic("integer modulo by zero");
        seti(r, i, (int64_t)(x % y));
        return 1;
    case OP_LT: seti(r, i, x < y); return 1;
    case OP_LE: seti(r, i, x <= y); return 1;
    case OP_GT: seti(r, i, x > y); return 1;
    case OP_GE: seti(r, i, x >= y); return 1;
    case OP_MAX2: seti(r, i, (int64_t)(x > y ? x : y)); return 1;
    case OP_MIN2: seti(r, i, (int64_t)(x < y ? x : y)); return 1;
    case OP_SHR: seti(r, i, USHR64(x, y)); return 1;
    default: return 0;
    }
}

static void binop_range(void *vc, int64_t lo, int64_t hi) {
    binop_ctx *c = (binop_ctx *)vc;
    if (binop_fast(c, lo, hi)) return;
    int op = c->op;
    int floaty = IS_FLOAT(c->a->dtype) || IS_FLOAT(c->b->dtype);
    for (int64_t i = lo; i < hi; i++) {
        int64_t ia = i * c->sa, ib = i * c->sb;
        mim_val *r = c->r;
        if (floaty || op == OP_DIV) { /* note: OP_IDIV on ints stays integer */
            double x = getf(c->a, ia), y = getf(c->b, ib);
            if (r->dtype == MIM_F32 || (is_cmp(op) && c->f32)) { /* f32 arithmetic: f32 operands */
                x = (double)(float)x;
                y = (double)(float)y;
            }
            switch (op) {
            case OP_ADD: setf(r, i, x + y); break;
            case OP_SUB: setf(r, i, x - y); break;
            case OP_MUL: setf(r, i, x * y); break;
            case OP_DIV: setf(r, i, x / y); break;
            case OP_MOD: setf(r, i, fmod(x, y)); break;
            case OP_EQ: seti(r, i, x == y); break;
            case OP_NE: seti(r, i, x != y); break;
            case OP_LT: seti(r, i, x < y); break;
            case OP_LE: seti(r, i, x <= y); break;
            case OP_GT: seti(r, i, x > y); break;
            case OP_GE: seti(r, i, x >= y); break;
            case OP_AND: seti(r, i, x != 0 && y != 0); break;
            case OP_OR: seti(r, i, x != 0 || y != 0); break;
            case OP_IDIV: setf(r, i, floor(x / y)); break;
            case OP_MAX2: setf(r, i, x > y ? x : y); break;
            case OP_MIN2: setf(r, i, x < y ? x : y); break;
            }
        } else {
            int64_t x = geti(c->a, ia), y = geti(c->b, ib);
            if (c->it) { /* sized arithmetic: operands of that type (each wraps into it) */
                x = wrap_dt(c->it, x);
                y = wrap_dt(c->it, y);
                if (c->it == MIM_U64 && sized_u64(r, i, op, (uint64_t)x, (uint64_t)y)) continue;
                if (op == OP_USHR && !dt_unsigned(c->it)) x &= (int64_t)(((uint64_t)1 << dt_bits(c->it)) - 1);
            }
            switch (op) {
            case OP_ADD: seti(r, i, (int64_t)((uint64_t)x + (uint64_t)y)); break;
            case OP_SUB: seti(r, i, (int64_t)((uint64_t)x - (uint64_t)y)); break;
            case OP_MUL: seti(r, i, (int64_t)((uint64_t)x * (uint64_t)y)); break;
            case OP_MOD:
                if (y == 0) mim_panic("integer modulo by zero");
                seti(r, i, floormod(x, y));
                break;
            case OP_EQ: seti(r, i, x == y); break;
            case OP_NE: seti(r, i, x != y); break;
            case OP_LT: seti(r, i, x < y); break;
            case OP_LE: seti(r, i, x <= y); break;
            case OP_GT: seti(r, i, x > y); break;
            case OP_GE: seti(r, i, x >= y); break;
            case OP_AND: seti(r, i, x && y); break;
            case OP_OR: seti(r, i, x || y); break;
            case OP_IDIV: seti(r, i, floordiv(x, y)); break;
            case OP_MAX2: seti(r, i, x > y ? x : y); break;
            case OP_MIN2: seti(r, i, x < y ? x : y); break;
            case OP_BAND: seti(r, i, x & y); break;
            case OP_BOR: seti(r, i, x | y); break;
            case OP_BXOR: seti(r, i, x ^ y); break;
            case OP_SHL: seti(r, i, SHL64(x, y)); break;
            case OP_SHR: seti(r, i, SHR64(x, y)); break;
            case OP_USHR: seti(r, i, USHR64(x, y)); break;
            }
        }
    }
}

mim_val *mim_std_concat(mim_val *xs, mim_val *ys);
int64_t mim_str_cmp(mim_val *a, mim_val *b);
int64_t mim_equal(const mim_val *a, const mim_val *b);
static mim_val *scalar_at(const mim_val *xs, int64_t i);
static mim_val *slot_get(const mim_val *o, int64_t i);

/* a list whose elements are all lists of numbers or truth values (not texts),
 * or lists of such lists: rows, as `[[1 2] [3 4]]` */
static int rows_of_numbers(const mim_val *v) {
    if (v->dtype != MIM_BOXED || v->rank != 1 || v->len == 0) return 0;
    for (int64_t i = 0; i < v->len; i++) {
        const mim_val *e = ((mim_val *const *)v->data)[i];
        if (!e) return 0;
        if (IS_HANDLES(e)) { if (!rows_of_numbers(e)) return 0; }
        else if (e->rank == 0 || e->dtype == MIM_CHAR) return 0;
    }
    return 1;
}
static int plain_number(const mim_val *v) { return !IS_HANDLES(v) && v->rank == 0 && v->dtype != MIM_CHAR; }

static mim_val *reduce(int prim, mim_val *a);
mim_val *mim_binop(int32_t op, mim_val *a, mim_val *b);
/* each row of a list of rows reduced (prim >= 0) or combined by op, packed as a literal would be */
static mim_val *each_row(mim_val *a, mim_val *b, int ra, int rb, int32_t op, int prim) {
    int64_t n = ra ? a->len : b->len;
    mim_val **out = malloc((size_t)n * sizeof *out);
    if (!out) mim_panic("out of memory");
    for (int64_t i = 0; i < n; i++) {
        mim_val *ea = ra ? ((mim_val **)a->data)[i] : a;
        if (prim >= 0) { out[i] = reduce(prim, ea); continue; }
        mim_val *eb = rb ? ((mim_val **)b->data)[i] : b;
        out[i] = mim_binop(op, ea, eb);
    }
    mim_val *r = mim_array_lit(n, out);
    for (int64_t i = 0; i < n; i++) mim_release(out[i]);
    free(out);
    return r;
}

static mim_val *cplx_binop(int op, mim_val *a, mim_val *b);
mim_val *mim_binop(int32_t op, mim_val *a, mim_val *b) {
    need(a, "operator");
    need(b, "operator");
    if (__builtin_expect(IS_CPLX(a->dtype) || IS_CPLX(b->dtype), 0) && !IS_HANDLES(a) && !IS_HANDLES(b)) return cplx_binop(op, a, b);
    /* "a" + "b" joins strings (adding character codes is never meant) */
    if (op == OP_ADD && a->dtype == MIM_CHAR && b->dtype == MIM_CHAR && a->rank == 1 && b->rank == 1) return mim_std_concat(a, b);
    if ((op == OP_EQ || op == OP_NE) && a->dtype == MIM_CHAR && b->dtype == MIM_CHAR && a->rank == 1 && b->rank == 1) {
        int eq = a->len == b->len && memcmp(a->data, b->data, (size_t)a->len) == 0;
        return mim_bool(op == OP_EQ ? eq : !eq);
    }
    /* strings order as whole values (byte-wise lexicographic) */
    if (op >= OP_LT && op <= OP_GE && a->dtype == MIM_CHAR && b->dtype == MIM_CHAR && a->rank == 1 && b->rank == 1) {
        int64_t c = mim_str_cmp(a, b);
        return mim_bool(op == OP_LT ? c < 0 : op == OP_LE ? c <= 0 : op == OP_GT ? c > 0 : c >= 0);
    }
    if (IS_HANDLES(a) || IS_HANDLES(b)) {
        /* a list of rows of numbers (`[[1 2] [3 4]]`, `[[bool]]`) works row by
         * row, as a matrix made by ⥊ does: with one number on the other side,
         * or, for arithmetic, with another list of rows of the same length.
         * Two lists of rows compared with == / != still compare whole rows. */
        int ra = rows_of_numbers(a), rb = rows_of_numbers(b);
        int eqop = op == OP_EQ || op == OP_NE;
        if ((ra && (rb ? !eqop : plain_number(b))) || (rb && !ra && plain_number(a))) {
            if (ra && rb && a->len != b->len) mim_panic("length mismatch: lists of rows of different lengths");
            return each_row(a, b, ra, rb, op, -1);
        }
        /* == / != compare records, variants, tuples and maps as whole values;
         * on two lists (or a list and one value) they compare elementwise */
        if (op != OP_EQ && op != OP_NE) mim_panic("arithmetic is not defined on records or lists of values");
        if (a->dtype == MIM_MAP || b->dtype == MIM_MAP || (a->rank == 0 && b->rank == 0)) {
            int eq = (int)mim_equal(a, b);
            return mim_bool(op == OP_EQ ? eq : !eq);
        }
        /* a text next to a list of texts (or of other values) is one value,
         * compared with each element: `["a" "b"] == "a"` */
        int wa = a->rank == 1 && !(a->dtype == MIM_CHAR && IS_HANDLES(b));
        int wb = b->rank == 1 && !(b->dtype == MIM_CHAR && IS_HANDLES(a));
        if (wa && wb && a->len != b->len) mim_panic("length mismatch in ==");
        int64_t n = wa ? a->len : b->len;
        mim_val *r = alloc(MIM_BOOL, 1, n);
        for (int64_t i = 0; i < n; i++) {
            mim_val *ea = wa ? scalar_at(a, i) : a, *eb = wb ? scalar_at(b, i) : b;
            int eq = (int)mim_equal(ea, eb);
            if (ea != a) mim_release(ea);
            if (eb != b) mim_release(eb);
            seti(r, i, op == OP_EQ ? eq : !eq);
        }
        return r;
    }
    int64_t n;
    const mim_val *like = NULL; /* the operand whose shape the result takes */
    if (a->rank == 0 && b->rank == 0) n = 1;
    else if (a->rank == 0) { n = b->len; like = b; }
    else if (b->rank == 0) { n = a->len; like = a; }
    else {
        if (!same_shape(a, b)) {
            char buf[200];
            if (a->rank == 1 && b->rank == 1) {
                snprintf(buf, sizeof buf, "length mismatch: %lld vs %lld", (long long)a->len, (long long)b->len);
            } else {
                char sa[80], sb[80];
                fmt_shape(sa, sizeof sa, a);
                fmt_shape(sb, sizeof sb, b);
                snprintf(buf, sizeof buf, "shape mismatch: %s vs %s", sa, sb);
            }
            mim_panic(buf);
        }
        n = a->len;
        like = a;
    }
    int floaty = IS_FLOAT(a->dtype) || IS_FLOAT(b->dtype);
    int dt = is_cmp(op) ? MIM_BOOL : arith_dtype(a->dtype, a->rank, b->dtype, b->rank);
    if (op == OP_DIV && !IS_FLOAT(dt)) dt = MIM_F64; /* integers divided: a float */
    if (IS_BITOP(op)) {
        if (floaty || a->dtype == MIM_CHAR || b->dtype == MIM_CHAR) mim_panic("bitwise operators need integers");
        /* bool & bool stays bool (non-short-circuit logic on masks) */
        int it = arith_dtype(a->dtype, a->rank, b->dtype, b->rank);
        dt = (a->dtype == MIM_BOOL && b->dtype == MIM_BOOL && op <= OP_BXOR) ? MIM_BOOL : IS_SIZED(it) ? it : MIM_I64;
    }
    int jt = arith_dtype(a->dtype, a->rank, b->dtype, b->rank);
    if (!like && (dt == MIM_BOOL || dt == MIM_I64)) {
        /* two scalars giving a truth value or an integer: computed on the
         * stack, then the runtime's own true/false or small integer (no
         * allocation for those; `op == 0` on a dynamic value ran here once
         * per step and allocated every result) */
        _Alignas(16) unsigned char buf[sizeof(mim_val) + 16];
        mim_val *t = (mim_val *)(void *)buf;
        t->rc = MIM_IMMORTAL;
        t->dtype = dt;
        t->rank = 0;
        t->len = 1;
        t->desc = NULL;
        binop_ctx c1 = {op, a, b, t, 0, 0, jt == MIM_F32, IS_SIZED(jt) ? jt : 0};
        binop_range(&c1, 0, 1);
        int64_t x = geti(t, 0);
        return dt == MIM_BOOL ? mim_bool(x) : mim_int(x);
    }
    mim_val *r = like ? alloc_like(dt, like) : alloc(dt, 0, n);
    binop_ctx c = {op, a, b, r, a->rank == 0 ? 0 : 1, b->rank == 0 ? 0 : 1, jt == MIM_F32, IS_SIZED(jt) ? jt : 0};
    /* the fast loops index x[i] for vectors and x[0] for scalars */
    parallel_for(n, binop_range, &c);
    return r;
}

typedef struct { int op; const mim_val *a; mim_val *r; } unop_ctx;

static void unop_range(void *vc, int64_t lo, int64_t hi) {
    unop_ctx *c = (unop_ctx *)vc;
    for (int64_t i = lo; i < hi; i++) {
        if (c->op == UOP_NOT) seti(c->r, i, getf(c->a, i) == 0);
        else if (c->op == UOP_BNOT) seti(c->r, i, c->a->dtype == MIM_BOOL ? !geti(c->a, i) : ~geti(c->a, i));
        else if (c->op == UOP_ABS) {
            if (IS_FLOAT(c->a->dtype)) setf(c->r, i, fabs(getf(c->a, i)));
            else { int64_t x = geti(c->a, i); seti(c->r, i, x < 0 && !dt_unsigned(c->a->dtype) ? -x : x); }
        }
        else if (IS_FLOAT(c->a->dtype)) setf(c->r, i, -getf(c->a, i));
        else seti(c->r, i, -geti(c->a, i));
    }
}

static mim_val *cplx_unop(int op, mim_val *a);
mim_val *mim_unop(int32_t op, mim_val *a) {
    need(a, "operator");
    if (__builtin_expect(IS_CPLX(a->dtype), 0)) return cplx_unop(op, a);
    if (op == UOP_BNOT && (IS_FLOAT(a->dtype) || a->dtype == MIM_CHAR)) mim_panic("`~` needs an integer");
    int keep = a->dtype == MIM_F64 || a->dtype == MIM_F32 || IS_SIZED(a->dtype);
    int dt = op == UOP_NOT || (op == UOP_BNOT && a->dtype == MIM_BOOL) ? MIM_BOOL : (keep ? a->dtype : MIM_I64);
    if (a->rank == 0 && (dt == MIM_BOOL || dt == MIM_I64)) {
        /* a scalar giving a truth value or an integer: the runtime's own
         * true/false or small integer, as in mim_binop */
        _Alignas(16) unsigned char buf[sizeof(mim_val) + 16];
        mim_val *t = (mim_val *)(void *)buf;
        t->rc = MIM_IMMORTAL;
        t->dtype = dt;
        t->rank = 0;
        t->len = 1;
        t->desc = NULL;
        unop_ctx c1 = {op, a, t};
        unop_range(&c1, 0, 1);
        int64_t x = geti(t, 0);
        return dt == MIM_BOOL ? mim_bool(x) : mim_int(x);
    }
    mim_val *r = alloc_like(dt, a);
    unop_ctx c = {op, a, r};
    parallel_for(a->len, unop_range, &c);
    return r;
}

/* ==== printing =========================================================== */

/* A growable byte buffer: values are formatted into it, then printed or
 * turned into a string (interpolation). */
typedef struct { char *p; size_t n, cap; } sbuf;

static void sb_put(sbuf *b, const char *s, size_t n) {
    if (b->n + n + 1 > b->cap) {
        b->cap = (b->n + n + 1) * 2;
        b->p = (char *)realloc(b->p, b->cap);
        if (!b->p) mim_panic("out of memory");
    }
    memcpy(b->p + b->n, s, n);
    b->n += n;
}
static void sb_str(sbuf *b, const char *s) { sb_put(b, s, strlen(s)); }

/* Decimal digits of an integer (what printf's %lld writes, without printf). */
static size_t fmt_i64(char *out, int64_t x) {
    /* two digits a division, written from the end */
    static const char pairs[201] = "00010203040506070809101112131415161718192021222324252627282930313233343536373839"
                                   "40414243444546474849505152535455565758596061626364656667686970717273747576777879"
                                   "8081828384858687888990919293949596979899";
    char tmp[24];
    size_t n = sizeof tmp;
    uint64_t u = x < 0 ? (uint64_t)0 - (uint64_t)x : (uint64_t)x;
    while (u >= 100) {
        unsigned d = (unsigned)(u % 100);
        u /= 100;
        tmp[--n] = pairs[2 * d + 1];
        tmp[--n] = pairs[2 * d];
    }
    if (u >= 10) {
        tmp[--n] = pairs[2 * u + 1];
        tmp[--n] = pairs[2 * u];
    } else tmp[--n] = (char)('0' + u);
    size_t o = 0;
    if (x < 0) out[o++] = '-';
    memcpy(out + o, tmp + n, sizeof tmp - n);
    return o + sizeof tmp - n;
}

static void sb_i64(sbuf *b, int64_t x) {
    char buf[24];
    sb_put(b, buf, fmt_i64(buf, x));
}

static void fmt_f64(char *buf, size_t n, double x); /* (mimic_own.c) */

static void fmt_cplx(sbuf *b, const mim_val *v, int64_t i);
static void fmt_elem(sbuf *b, const mim_val *v, int64_t i) {
    char buf[64];
    switch (v->dtype) {
    case MIM_C128:
    case MIM_C64: fmt_cplx(b, v, i); break; /* 3j4, ¯2j0.5, 1.5j¯1 */
    case MIM_I64:
    case MIM_U8: (void)buf; sb_i64(b, geti(v, i)); break;
    case MIM_BOOL: sb_str(b, geti(v, i) ? "true" : "false"); break;
    case MIM_CHAR: { char c = (char)geti(v, i); sb_put(b, &c, 1); break; }
    case MIM_F64: {
        double x = getf(v, i);
        fmt_f64(buf, sizeof buf, x);
        sb_str(b, buf);
        if (isfinite(x) && !strpbrk(buf, ".e")) sb_str(b, ".0");
        break;
    }
    case MIM_I32:
    case MIM_I8:
    case MIM_I16:
    case MIM_U16:
    case MIM_U32: sb_i64(b, geti(v, i)); break;
    case MIM_U64: sb_put(b, buf, (size_t)snprintf(buf, sizeof buf, "%llu", (unsigned long long)(uint64_t)geti(v, i))); break;
    case MIM_F32: {
        /* the shortest text that reads back as the same f32 */
        float x = ((const float *)v->data)[i];
        if (isnan(x) || isinf(x)) { /* (as fmt_f64) */
            fmt_f64(buf, sizeof buf, (double)x);
            sb_str(b, buf);
            break;
        }
        for (int prec = 6; prec <= 9; prec++) {
            snprintf(buf, sizeof buf, "%.*g", prec, (double)x);
            if (strtof(buf, NULL) == x) break;
        }
        sb_str(b, buf);
        if (isfinite(x) && !strpbrk(buf, ".e")) sb_str(b, ".0");
        break;
    }
    }
}

/* `quoted`: strings nested inside lists/records print with quotes */
static void fmt_val(sbuf *b, const mim_val *v, int quoted) {
    if (!v) { sb_str(b, "()"); return; }
    if (v->dtype == MIM_MAP) {
        int64_t n = ((const int64_t *)(const void *)v->desc)[0]; /* map_meta.count */
        if (n == 0) { sb_str(b, "[:]"); return; }
        sb_str(b, "[");
        for (int64_t e = 0; e < n; e++) {
            if (e) sb_str(b, ", ");
            mim_val *k = map_key_box(v, map_ent(v, e)), *x = map_val_box(v, map_ent(v, e));
            fmt_val(b, k, 1);
            sb_str(b, ": ");
            fmt_val(b, x, 1);
            mim_release(k);
            mim_release(x);
        }
        sb_str(b, "]");
        return;
    }
    if (v->dtype == MIM_FN) {
        sb_str(b, "<fn ");
        sb_str(b, FN_DESC(v)->name ? FN_DESC(v)->name : "lambda");
        sb_str(b, ">");
        return;
    }
    if (v->dtype == MIM_OBJ) {
        const mim_desc *d = v->desc;
        if (d->variant) {
            sb_str(b, d->variant);
            if (v->len) {
                sb_str(b, "(");
                for (int64_t i = 0; i < v->len; i++) {
                    if (i) sb_str(b, ", ");
                    mim_val *f = slot_get(v, i);
                    fmt_val(b, f, 1);
                    mim_release(f);
                }
                sb_str(b, ")");
            }
        } else {
            sb_str(b, d->type_name);
            sb_str(b, " { ");
            for (int64_t i = 0; i < v->len; i++) {
                if (i) sb_str(b, ", ");
                sb_str(b, d->fields[i]);
                sb_str(b, ": ");
                mim_val *f = slot_get(v, i);
                fmt_val(b, f, 1);
                mim_release(f);
            }
            sb_str(b, " }");
        }
        return;
    }
    if (v->rank == 0) { fmt_elem(b, v, 0); return; }
    if (v->dtype == MIM_CHAR) {
        if (quoted) sb_str(b, "\"");
        sb_put(b, (const char *)v->data, (size_t)v->len);
        if (quoted) sb_str(b, "\"");
        return;
    }
    if (v->rank >= 2) {
        /* one row per line, a bracket per axis, a blank line between blocks:
         * [[1 2 3]
         *  [4 5 6]]                                                        */
        int R = v->rank;
        int64_t row = dim_of(v, R - 1), nrows = row ? v->len / row : 0;
        if (nrows == 0) { sb_str(b, "[]"); return; }
        int64_t S[16], acc = 1; /* S[j]: elements in one block of level j */
        for (int j = R - 1; j >= 0; j--) { acc *= dim_of(v, j); S[j] = acc; }
        for (int64_t r = 0; r < nrows; r++) {
            int64_t flat = r * row;
            int open = 0, close = 0;
            for (int j = 0; j <= R - 2; j++) {
                if (flat % S[j] == 0) open++;
                if ((flat + row) % S[j] == 0) close++;
            }
            if (r) {
                sb_str(b, "\n");
                for (int k = 0; k < open; k++) sb_str(b, "\n");
                for (int k = 0; k < R - 1 - open; k++) sb_str(b, " ");
            }
            for (int k = 0; k <= open; k++) sb_str(b, "[");
            for (int64_t i = 0; i < row; i++) {
                if (i) sb_str(b, " ");
                if (v->dtype == MIM_BOXED) fmt_val(b, ((mim_val **)v->data)[flat + i], 1);
                else fmt_elem(b, v, flat + i);
            }
            for (int k = 0; k <= close; k++) sb_str(b, "]");
        }
        return;
    }
    sb_str(b, "[");
    for (int64_t i = 0; i < v->len; i++) {
        if (i) sb_str(b, " ");
        if (v->dtype == MIM_BOXED) fmt_val(b, ((mim_val **)v->data)[i], 1);
        else fmt_elem(b, v, i);
    }
    sb_str(b, "]");
}

static void print_val(const mim_val *v) {
    /* a text written as it is: a program printing only texts (or one whose
     * print the compiler sees is of a text) needs no formatter, and with it
     * none of the C library's number formatting and parsing */
    if (v && v->dtype == MIM_CHAR && v->rank == 1) {
        if (v->len) fwrite(v->data, 1, (size_t)v->len, stdout);
        return;
    }
    sbuf b = {0};
    fmt_val(&b, v, 0);
    if (b.n) fwrite(b.p, 1, b.n, stdout);
    free(b.p);
}

/* ==== strings, records and variants ===================================== */

/* The text of a value, as `print` would show it (strings unquoted). */
mim_val *mim_format(mim_val *v) {
    if (v && v->dtype == MIM_CHAR && v->rank == 1) { mim_retain(v); return v; }
    sbuf b = {0};
    fmt_val(&b, v, 0);
    mim_val *r = mim_str(b.p ? b.p : "", (int64_t)b.n);
    free(b.p);
    return r;
}

/* An integer as text (interpolation of an unboxed i64). */
mim_val *mim_format_i64(int64_t x) {
    char buf[24];
    return mim_str(buf, (int64_t)fmt_i64(buf, x));
}

/* Concatenate `n` strings (interpolation). */
mim_val *mim_concat(int64_t n, mim_val **parts) {
    int64_t total = 0;
    for (int64_t i = 0; i < n; i++) total += parts[i]->len;
    mim_val *r = alloc(MIM_CHAR, 1, total);
    int64_t o = 0;
    for (int64_t i = 0; i < n; i++) {
        memcpy((char *)r->data + o, parts[i]->data, (size_t)parts[i]->len);
        o += parts[i]->len;
    }
    return r;
}

/* -1, 0 or 1: byte-wise lexicographic order of two strings */
int64_t mim_str_cmp(mim_val *a, mim_val *b) {
    need(a, "string comparison");
    need(b, "string comparison");
    int64_t n = a->len < b->len ? a->len : b->len;
    int c = memcmp(a->data, b->data, (size_t)n);
    if (c != 0) return c < 0 ? -1 : 1;
    return a->len < b->len ? -1 : a->len > b->len ? 1 : 0;
}

int64_t mim_str_eq(mim_val *a, mim_val *b) {
    need(a, "string comparison");
    need(b, "string comparison");
    return a->dtype == MIM_CHAR && b->dtype == MIM_CHAR && a->len == b->len && memcmp(a->data, b->data, (size_t)a->len) == 0;
}

/* A record or variant from `n` borrowed field values. */
/* ---- raw number fields (mim_desc.raw) ---- */

static inline int slot_raw(const mim_val *o, int64_t i) { return o->desc && i < 64 && ((o->desc->raw >> i) & 1); }

/* field i of a record as a value (owned): a raw number is boxed */
static mim_val *slot_get(const mim_val *o, int64_t i) {
    if (!slot_raw(o, i)) {
        mim_val *f = ((mim_val **)o->data)[i];
        mim_retain(f);
        return f;
    }
    uint64_t bits = ((const uint64_t *)o->data)[i];
    if (MIM_SLOT_U64(o->desc, i)) return mim_intk(MIM_U64, (int64_t)bits);
    if ((o->desc->fbits >> i) & 1) {
        double x;
        memcpy(&x, &bits, sizeof x);
        return mim_float(x);
    }
    if ((o->desc->bbits >> i) & 1) return mim_bool(bits != 0);
    return mim_int((int64_t)bits);
}

/* store v (borrowed) in the empty field i of a new record */
static void slot_init(mim_val *o, int64_t i, mim_val *v) {
    need(v, "record field");
    if (!slot_raw(o, i)) {
        mim_retain(v);
        ((mim_val **)o->data)[i] = v;
        return;
    }
    if (v->rank != 0 || v->dtype == MIM_CHAR || IS_HANDLES(v)) {
        char buf[160];
        snprintf(buf, sizeof buf, "field `%s` holds a number, found %s", o->desc->fields ? o->desc->fields[i] : "?", dtname(v));
        mim_panic(buf);
    }
    uint64_t bits;
    if (MIM_SLOT_U64(o->desc, i)) {
        bits = (uint64_t)geti(v, 0);
    } else if ((o->desc->fbits >> i) & 1) {
        double x = IS_FLOAT(v->dtype) ? getf(v, 0) : (double)geti(v, 0);
        memcpy(&bits, &x, sizeof bits);
    } else if ((o->desc->bbits >> i) & 1) {
        bits = IS_FLOAT(v->dtype) ? getf(v, 0) != 0 : geti(v, 0) != 0;
    } else {
        if (IS_FLOAT(v->dtype)) {
            double x = getf(v, 0);
            if (x != (double)(int64_t)x) mim_panic("an integer field cannot hold a fraction");
            bits = (uint64_t)(int64_t)x;
        } else {
            bits = (uint64_t)geti(v, 0);
        }
    }
    ((uint64_t *)o->data)[i] = bits;
}

/* a copy of a record: raw fields copied, handles retained */
static mim_val *obj_clone(const mim_val *o) {
    mim_val *v = alloc(MIM_OBJ, 0, o->len);
    v->desc = o->desc;
    memcpy(v->data, o->data, sizeof(mim_val *) * (size_t)o->len);
    for (int64_t i = 0; i < o->len; i++)
        if (!slot_raw(o, i)) mim_retain(((mim_val **)v->data)[i]);
    return v;
}

mim_val *mim_obj(const mim_desc *d, int64_t n, mim_val **fields) {
    mim_val *v = alloc(MIM_OBJ, 0, n);
    v->desc = d;
    for (int64_t i = 0; i < n; i++) slot_init(v, i, fields[i]);
    return v;
}

/* ==== function values ==================================================== */

mim_val *mim_closure(const mim_fn_desc *d, int64_t nenv, mim_val **env) {
    mim_val *v = alloc(MIM_FN, 0, nenv);
    v->desc = (const mim_desc *)(const void *)d;
    for (int64_t i = 0; i < nenv; i++) {
        mim_retain(env[i]);
        ((mim_val **)v->data)[i] = env[i];
    }
    return v;
}

/* A closure that is pure as long as the function values it captures are:
 * the pure description when they all are, else the other one. (Data never
 * holds functions with effects, E0605, so only direct captures matter.) */
mim_val *mim_closure_checked(const mim_fn_desc *pure, const mim_fn_desc *effects, int64_t nenv, mim_val **env) {
    const mim_fn_desc *d = pure;
    for (int64_t i = 0; i < nenv; i++)
        if (env[i] && env[i]->dtype == MIM_FN && !FN_DESC(env[i])->pure) d = effects;
    return mim_closure(d, nenv, env);
}

mim_val *mim_call(mim_val *f, int32_t argc, mim_val **args) {
    need(f, "function call");
    if (f->dtype != MIM_FN) {
        char buf[128];
        snprintf(buf, sizeof buf, "cannot call a value of type %s", dtname(f));
        mim_panic(buf);
    }
    const mim_fn_desc *d = FN_DESC(f);
    if (d->arity != argc) {
        char buf[160];
        snprintf(buf, sizeof buf, "%s takes %d argument(s), but %d were given", d->name ? d->name : "the function", d->arity, argc);
        mim_panic(buf);
    }
    return d->code((mim_val *const *)f->data, (mim_val *const *)args);
}

static mim_val *obj_check(mim_val *o, const char *what) {
    need(o, what);
    if (o->dtype != MIM_OBJ) {
        char buf[128];
        snprintf(buf, sizeof buf, "%s: expected a record or variant, found %s", what, dtname(o));
        mim_panic(buf);
    }
    return o;
}

int64_t mim_obj_tag(mim_val *o) { return obj_check(o, "match")->desc->tag; }

/* Field `i` (owned). */
mim_val *mim_obj_get(mim_val *o, int64_t i) {
    obj_check(o, "field access");
    if (i < 0 || i >= o->len) mim_panic("field index out of range");
    return slot_get(o, i);
}

/* Field i taken out of a record or tuple held nowhere else (owned): its
 * slot left empty, so the value is not shared with it and can be changed in
 * place (a loop step's `put(s.1, …)` on its tuple state, the state's last
 * use of that field; the compiler sees to it that the slot is not read
 * again). Held elsewhere too: a reference, as mim_obj_get. */
mim_val *mim_obj_take(mim_val *o, int64_t i) {
    obj_check(o, "field access");
    if (i < 0 || i >= o->len) mim_panic("field index out of range");
    if (slot_raw(o, i) || __atomic_load_n(&o->rc, __ATOMIC_ACQUIRE) != 1) return slot_get(o, i);
    mim_val **h = (mim_val **)o->data;
    mim_val *v = h[i];
    h[i] = NULL;
    return v;
}

/* Field by name, when the record type is only known at run time (owned). */
mim_val *mim_obj_get_named(mim_val *o, const char *name) {
    obj_check(o, "field access");
    const mim_desc *d = o->desc;
    if (d->fields)
        for (int32_t i = 0; i < d->nfields; i++)
            if (strcmp(d->fields[i], name) == 0) return mim_obj_get(o, i);
    /* a tuple's fields are its positions: `t.0`, `t.1` */
    if (d->variant && !d->variant[0] && name[0] >= '0' && name[0] <= '9') {
        char *end;
        long k = strtol(name, &end, 10);
        if (!*end && k < o->len) return mim_obj_get(o, k);
    }
    char buf[160];
    snprintf(buf, sizeof buf, "`%s` has no field `%s`", d->variant ? d->variant : d->type_name, name);
    mim_panic(buf);
    return NULL;
}

/* `let x = v else { … }`: 1 for Some(_)/Ok(_), 0 for None/Err(_). */
int64_t mim_unwrap_ok(mim_val *v) {
    obj_check(v, "`let … else`");
    const char *t = v->desc->type_name;
    if (strcmp(t, "Option") != 0 && strcmp(t, "Result") != 0) {
        char buf[160];
        snprintf(buf, sizeof buf, "`let … else` needs an Option or Result, found %s", t);
        mim_panic(buf);
    }
    return v->desc->tag == 0;
}

/* ---- route patterns: "/users/{id: i64}/posts/{slug}" ---------------------
 * kinds[i]: 0 = literal text (texts[i]), 1 = str capture, 2 = i64, 3 = f64.
 * Captures are non-empty, never contain '/', and are matched shortest-first. */

static int capture_ok(const char *s, int64_t n, int64_t kind) {
    if (kind == 2) {
        int64_t i = (s[0] == '-') ? 1 : 0;
        if (i >= n) return 0;
        for (; i < n; i++)
            if (s[i] < '0' || s[i] > '9') return 0;
        return 1;
    }
    if (kind == 3) {
        char buf[64];
        if (n >= (int64_t)sizeof buf) return 0;
        memcpy(buf, s, (size_t)n);
        buf[n] = 0;
        char *end;
        strtod(buf, &end);
        return end == buf + n;
    }
    return 1;
}

static int route_rec(const char *s, int64_t len, int64_t si, int64_t pi, int64_t n, const int64_t *kinds,
                     const char *const *texts, int64_t *cs, int64_t *ce, int ci) {
    if (pi == n) return si == len;
    if (kinds[pi] == 0) {
        int64_t tl = (int64_t)strlen(texts[pi]);
        if (si + tl > len || memcmp(s + si, texts[pi], (size_t)tl) != 0) return 0;
        return route_rec(s, len, si + tl, pi + 1, n, kinds, texts, cs, ce, ci);
    }
    for (int64_t e = si + 1; e <= len; e++) {
        if (s[e - 1] == '/') break;
        if (pi + 1 == n && e != len) continue; /* the last part takes the rest */
        if (!capture_ok(s + si, e - si, kinds[pi])) continue;
        cs[ci] = si;
        ce[ci] = e;
        if (route_rec(s, len, e, pi + 1, n, kinds, texts, cs, ce, ci + 1)) return 1;
    }
    return 0;
}

/* Returns 1 on a match; when `out` is non-NULL it receives the captures (owned). */
int64_t mim_route(mim_val *str, int64_t n, const int64_t *kinds, const char *const *texts, mim_val **out) {
    need(str, "route pattern");
    if (str->dtype != MIM_CHAR || str->rank != 1) return 0;
    int64_t cs[32], ce[32];
    if (n > 32) mim_panic("route pattern has too many parts");
    if (!route_rec((const char *)str->data, str->len, 0, 0, n, kinds, texts, cs, ce, 0)) return 0;
    if (out) {
        const char *s = (const char *)str->data;
        int k = 0;
        for (int64_t i = 0; i < n; i++) {
            if (kinds[i] == 0) continue;
            int64_t a = cs[k], len = ce[k] - cs[k];
            char buf[64];
            if (kinds[i] == 1) out[k] = mim_str(s + a, len);
            else {
                memcpy(buf, s + a, (size_t)(len < 63 ? len : 63));
                buf[len < 63 ? len : 63] = 0;
                out[k] = kinds[i] == 2 ? mim_int(strtoll(buf, NULL, 10)) : mim_float(strtod(buf, NULL));
            }
            k++;
        }
    }
    return 1;
}

/* For code compiled through the Mimic IR: whether a route pattern matches
 * `str`, as `mim_route`, with capture k's start and end at spans[2k] and
 * spans[2k + 1]; then each capture read from them. */
int64_t mim_route_spans(mim_val *str, int64_t n, const int64_t *kinds, const char *const *texts, int64_t *spans) {
    int64_t cs[32], ce[32];
    if (n > 32) mim_panic("route pattern has too many parts");
    if (!route_rec((const char *)str->data, str->len, 0, 0, n, kinds, texts, cs, ce, 0)) mim_panic("route pattern does not match");
    int k = 0;
    for (int64_t i = 0; i < n; i++) {
        if (kinds[i] == 0) continue;
        spans[2 * k] = cs[k];
        spans[2 * k + 1] = ce[k];
        k++;
    }
    return k;
}

mim_val *mim_route_text(mim_val *str, const int64_t *spans, int64_t k) {
    return mim_str((const char *)str->data + spans[2 * k], spans[2 * k + 1] - spans[2 * k]);
}

static void route_num(mim_val *str, const int64_t *spans, int64_t k, char *buf) {
    int64_t len = spans[2 * k + 1] - spans[2 * k];
    memcpy(buf, (const char *)str->data + spans[2 * k], (size_t)(len < 63 ? len : 63));
    buf[len < 63 ? len : 63] = 0;
}

int64_t mim_route_int(mim_val *str, const int64_t *spans, int64_t k) {
    char buf[64];
    route_num(str, spans, k, buf);
    return strtoll(buf, NULL, 10);
}

double mim_route_float(mim_val *str, const int64_t *spans, int64_t k) {
    char buf[64];
    route_num(str, spans, k, buf);
    return strtod(buf, NULL);
}

/* `{ o with field_i: v }`. CONSUMES `o` (borrows `v`): when the caller held
 * the only reference the record is updated in place, otherwise it is copied. */
/* A record to update in place (owned): itself when nothing else holds it,
 * else a copy (the original released). For compiled `{ r with … }`. */
mim_val *mim_obj_unique(mim_val *o) {
    obj_check(o, "record update");
    if (__atomic_load_n(&o->rc, __ATOMIC_ACQUIRE) == 1) return o;
    mim_val *r = obj_clone(o);
    mim_release(o);
    return r;
}

mim_val *mim_obj_with(mim_val *o, int64_t i, mim_val *v) {
    obj_check(o, "record update");
    need(v, "record update");
    if (i < 0 || i >= o->len) mim_panic("field index out of range");
    mim_val *r;
    if (__atomic_load_n(&o->rc, __ATOMIC_ACQUIRE) == 1) {
        r = o;
    } else {
        r = obj_clone(o);
        mim_release(o);
    }
    mim_val **h = (mim_val **)r->data;
    if (slot_raw(r, i)) {
        slot_init(r, i, v); /* overwrites the number */
        return r;
    }
    mim_retain(v);
    mim_release(h[i]);
    h[i] = v;
    return r;
}

/* ==== reductions ========================================================= */

/* Each chunk reduces into its own slot; slots are combined in chunk order,
 * so the result does not depend on the thread count. */
typedef struct {
    int prim;
    const mim_val *a;
    double *pf;
    int64_t *pi;
} reduce_ctx;

static void reduce_range(void *vc, int64_t lo, int64_t hi) {
    reduce_ctx *c = (reduce_ctx *)vc;
    int64_t slot = lo / g_grain;
    if (c->pf && c->a->dtype != MIM_F64) {
        /* f32: every step rounded to f32 (the result of f32 arithmetic) */
        int r32 = c->a->dtype == MIM_F32;
        double acc = getf(c->a, lo);
        for (int64_t i = lo + 1; i < hi; i++) {
            double x = getf(c->a, i);
            switch (c->prim) {
            case P_SUM: acc += x; break;
            case P_PRODUCT: acc *= x; break;
            case P_MAX: acc = x > acc ? x : acc; break;
            case P_MIN: acc = x < acc ? x : acc; break;
            }
            if (r32) acc = (double)(float)acc;
        }
        c->pf[slot] = acc;
    } else if (c->pf) {
        const double *x = (const double *)c->a->data;
        double acc = x[lo];
        switch (c->prim) {
        case P_SUM: for (int64_t i = lo + 1; i < hi; i++) acc += x[i]; break;
        case P_PRODUCT: for (int64_t i = lo + 1; i < hi; i++) acc *= x[i]; break;
        case P_MAX: for (int64_t i = lo + 1; i < hi; i++) acc = x[i] > acc ? x[i] : acc; break;
        case P_MIN: for (int64_t i = lo + 1; i < hi; i++) acc = x[i] < acc ? x[i] : acc; break;
        }
        c->pf[slot] = acc;
    } else if (c->a->dtype == MIM_U64 && (c->prim == P_MAX || c->prim == P_MIN)) {
        /* (u64: ordered unsigned) */
        const uint64_t *x = (const uint64_t *)c->a->data;
        uint64_t m = x[lo];
        if (c->prim == P_MAX)
            for (int64_t i = lo + 1; i < hi; i++) m = x[i] > m ? x[i] : m;
        else
            for (int64_t i = lo + 1; i < hi; i++) m = x[i] < m ? x[i] : m;
        c->pi[slot] = (int64_t)m;
    } else if (IS_INTDT(c->a->dtype) || c->a->dtype == MIM_BOOL) {
        /* integers of one width: a tight loop per operation (vectorised),
         * not a switch on the type and the operation per element */
        int64_t acc = geti(c->a, lo);
#define REDUCE_INT(T)                                                                                       \
    do {                                                                                                    \
        const T *x = (const T *)c->a->data;                                                                 \
        switch (c->prim) {                                                                                  \
        case P_SUM: {                                                                                       \
            uint64_t s = (uint64_t)acc;                                                                     \
            for (int64_t i = lo + 1; i < hi; i++) s += (uint64_t)(int64_t)x[i];                             \
            acc = (int64_t)s;                                                                               \
        } break;                                                                                            \
        case P_PRODUCT: {                                                                                   \
            uint64_t s = (uint64_t)acc;                                                                     \
            for (int64_t i = lo + 1; i < hi; i++) s *= (uint64_t)(int64_t)x[i];                             \
            acc = (int64_t)s;                                                                               \
        } break;                                                                                            \
        case P_MAX: for (int64_t i = lo + 1; i < hi; i++) acc = (int64_t)x[i] > acc ? (int64_t)x[i] : acc; break; \
        case P_MIN: for (int64_t i = lo + 1; i < hi; i++) acc = (int64_t)x[i] < acc ? (int64_t)x[i] : acc; break; \
        }                                                                                                   \
    } while (0)
        /* bytes (and truth values, 0 or 1, one byte each): a sum in 32-bit
         * blocks of 2^24 (255 × 2^24 < 2^32), the largest and least in
         * bytes, so the vector loop takes 4 and 16 times the lanes */
        int byte = c->a->dtype == MIM_U8 || c->a->dtype == MIM_BOOL;
        if (byte && c->prim == P_SUM) {
            const uint8_t *x = (const uint8_t *)c->a->data;
            uint64_t s = (uint64_t)acc;
            for (int64_t b = lo + 1; b < hi;) {
                int64_t e = hi - b > ((int64_t)1 << 24) ? b + ((int64_t)1 << 24) : hi;
                uint32_t t = 0;
                for (int64_t i = b; i < e; i++) t += x[i];
                s += t;
                b = e;
            }
            acc = (int64_t)s;
        } else if (byte && (c->prim == P_MAX || c->prim == P_MIN)) {
            const uint8_t *x = (const uint8_t *)c->a->data;
            uint8_t m = x[lo];
            if (c->prim == P_MAX)
                for (int64_t i = lo + 1; i < hi; i++) m = x[i] > m ? x[i] : m;
            else
                for (int64_t i = lo + 1; i < hi; i++) m = x[i] < m ? x[i] : m;
            acc = m;
        } else
            switch (c->a->dtype) {
            case MIM_I64: REDUCE_INT(int64_t); break;
            case MIM_I32: REDUCE_INT(int32_t); break;
            case MIM_U8: REDUCE_INT(uint8_t); break;
            case MIM_I8: REDUCE_INT(int8_t); break;
            case MIM_I16: REDUCE_INT(int16_t); break;
            case MIM_U16: REDUCE_INT(uint16_t); break;
            case MIM_U32: REDUCE_INT(uint32_t); break;
            case MIM_U64: REDUCE_INT(int64_t); break; /* (+ and ×: as bit patterns) */
            default: REDUCE_INT(uint8_t); break; /* bool: 0 or 1, one byte each */
            }
#undef REDUCE_INT
        c->pi[slot] = acc;
    } else {
        int64_t acc = geti(c->a, lo);
        for (int64_t i = lo + 1; i < hi; i++) {
            int64_t x = geti(c->a, i);
            switch (c->prim) {
            case P_SUM: acc = (int64_t)((uint64_t)acc + (uint64_t)x); break;
            case P_PRODUCT: acc = (int64_t)((uint64_t)acc * (uint64_t)x); break;
            case P_MAX: acc = x > acc ? x : acc; break;
            case P_MIN: acc = x < acc ? x : acc; break;
            }
        }
        c->pi[slot] = acc;
    }
}

typedef struct { int prim; const mim_val *a; mim_val *r; int64_t row; } rows_ctx;

/* reduce each row (the last axis) of a rank ≥ 2 array */
static void reduce_rows_range(void *vc, int64_t lo, int64_t hi) {
    rows_ctx *c = (rows_ctx *)vc;
    int64_t row = c->row;
    for (int64_t i = lo; i < hi; i++) {
        int64_t base = i * row;
        if (IS_FLOAT(c->r->dtype)) {
            int r32 = c->r->dtype == MIM_F32;
            double acc = c->prim == P_PRODUCT ? 1.0 : c->prim == P_SUM ? 0.0 : getf(c->a, base);
            for (int64_t j = 0; j < row; j++) {
                double x = getf(c->a, base + j);
                switch (c->prim) {
                case P_SUM: acc += x; break;
                case P_PRODUCT: acc *= x; break;
                case P_MAX: acc = x > acc ? x : acc; break;
                case P_MIN: acc = x < acc ? x : acc; break;
                }
                if (r32) acc = (double)(float)acc;
            }
            setf(c->r, i, acc);
        } else {
            int64_t acc = c->prim == P_PRODUCT ? 1 : c->prim == P_SUM ? 0 : geti(c->a, base);
            for (int64_t j = 0; j < row; j++) {
                int64_t x = geti(c->a, base + j);
                switch (c->prim) {
                case P_SUM: acc = (int64_t)((uint64_t)acc + (uint64_t)x); break;
                case P_PRODUCT: acc = (int64_t)((uint64_t)acc * (uint64_t)x); break;
                case P_MAX: acc = x > acc ? x : acc; break;
                case P_MIN: acc = x < acc ? x : acc; break;
                }
            }
            seti(c->r, i, acc);
        }
    }
}

static mim_val *cplx_reduce(int prim, mim_val *a);
static mim_val *reduce(int prim, mim_val *a) {
    /* +/ ×/ ⌈/ ⌊/ on a list of rows reduce each row, as on a matrix */
    if (rows_of_numbers(a)) return each_row(a, NULL, 1, 0, 0, prim);
    if (IS_HANDLES(a)) mim_panic("cannot reduce a list of records/strings/lists with an arithmetic primitive");
    if (a->rank == 0) { mim_retain(a); return a; }
    if (__builtin_expect(IS_CPLX(a->dtype), 0)) return cplx_reduce(prim, a);
    if (a->rank >= 2) {
        /* +/ ×/ ⌈/ ⌊/ on a matrix reduce each row: the result drops the last axis */
        int64_t row = dim_of(a, a->rank - 1);
        if (row == 0 && (prim == P_MAX || prim == P_MIN)) mim_panic("maximum/minimum of empty rows");
        int rdt = IS_FLOAT(a->dtype) || IS_SIZED(a->dtype) ? a->dtype : MIM_I64;
        mim_val *r = alloc_shaped(rdt, a->rank - 1, SHAPE(a));
        rows_ctx c = {prim, a, r, row};
        parallel_for(r->len, reduce_rows_range, &c);
        return r;
    }
    if (a->len == 0) {
        if (prim == P_SUM) return IS_SIZED(a->dtype) ? mim_intk(a->dtype, 0) : mim_int(0);
        if (prim == P_PRODUCT) return IS_SIZED(a->dtype) ? mim_intk(a->dtype, 1) : mim_int(1);
        mim_panic("maximum/minimum of an empty array");
    }
    int f = IS_FLOAT(a->dtype), r32 = a->dtype == MIM_F32;
    int64_t nc = nchunks_of(a->len);
    reduce_ctx c = {prim, a, NULL, NULL};
    /* one chunk (a short list, `all` of 9 truth values): its one partial
     * result on the stack, the loop run here */
    double one_f;
    int64_t one_i;
    if (nc == 1) {
        if (f) c.pf = &one_f;
        else c.pi = &one_i;
        reduce_range(&c, 0, a->len);
    } else {
        if (f) c.pf = (double *)malloc(sizeof(double) * (size_t)nc);
        else c.pi = (int64_t *)malloc(sizeof(int64_t) * (size_t)nc);
        parallel_for(a->len, reduce_range, &c);
    }
    mim_val *r;
    if (f) {
        double acc = c.pf[0];
        for (int64_t k = 1; k < nc; k++) {
            double x = c.pf[k];
            switch (prim) {
            case P_SUM: acc += x; break;
            case P_PRODUCT: acc *= x; break;
            case P_MAX: acc = x > acc ? x : acc; break;
            case P_MIN: acc = x < acc ? x : acc; break;
            }
            if (r32) acc = (double)(float)acc;
        }
        r = r32 ? mim_float32(acc) : mim_float(acc);
        if (nc > 1) free(c.pf);
    } else {
        int64_t acc = c.pi[0];
        for (int64_t k = 1; k < nc; k++) {
            int64_t x = c.pi[k];
            switch (prim) {
            case P_SUM: acc = (int64_t)((uint64_t)acc + (uint64_t)x); break;
            case P_PRODUCT: acc = (int64_t)((uint64_t)acc * (uint64_t)x); break;
            case P_MAX: acc = (a->dtype == MIM_U64 ? (uint64_t)x > (uint64_t)acc : x > acc) ? x : acc; break;
            case P_MIN: acc = (a->dtype == MIM_U64 ? (uint64_t)x < (uint64_t)acc : x < acc) ? x : acc; break;
            }
        }
        r = IS_SIZED(a->dtype) ? mim_intk(a->dtype, acc) : mim_int(acc); /* (sized: wrapping, as each step would) */
        if (nc > 1) free(c.pi);
    }
    return r;
}

/* ==== structural primitives ============================================== */

static mim_val *slice(mim_val *a, int64_t from, int64_t n) {
    mim_val *r = alloc(a->dtype, 1, n);
    memcpy(r->data, (char *)a->data + from * elsize(a->dtype), (size_t)n * elsize(a->dtype));
    retain_children(r);
    return r;
}

static void iota_range(void *vc, int64_t lo, int64_t hi) {
    int64_t *d = (int64_t *)vc;
    for (int64_t i = lo; i < hi; i++) d[i] = i;
}

/* ⍉: reverse the order of the axes (rows ↔ columns for a matrix) */
typedef struct { const mim_val *a; mim_val *r; } tr_ctx;

static void transpose2_range(void *vc, int64_t lo, int64_t hi) {
    tr_ctx *c = (tr_ctx *)vc;
    int64_t rows = dim_of(c->a, 0), cols = dim_of(c->a, 1);
    size_t es = elsize(c->a->dtype);
    for (int64_t j = lo; j < hi; j++) /* result row j = source column j */
        for (int64_t i = 0; i < rows; i++)
            memcpy((char *)c->r->data + (size_t)(j * rows + i) * es, (char *)c->a->data + (size_t)(i * cols + j) * es, es);
}

static mim_val *transpose(mim_val *a) {
    if (a->rank < 2) { mim_retain(a); return a; }
    int R = a->rank;
    int64_t dims[16];
    for (int k = 0; k < R; k++) dims[k] = dim_of(a, R - 1 - k);
    mim_val *r = alloc_shaped(a->dtype, R, dims);
    if (R == 2) {
        tr_ctx c = {a, r};
        parallel_for(dim_of(a, 1), transpose2_range, &c);
    } else {
        /* general rank: walk the result, map each index back */
        size_t es = elsize(a->dtype);
        int64_t stride[16], idx[16] = {0};
        stride[R - 1] = 1;
        for (int k = R - 2; k >= 0; k--) stride[k] = stride[k + 1] * dim_of(a, k + 1);
        for (int64_t f = 0; f < r->len; f++) {
            int64_t src = 0;
            for (int k = 0; k < R; k++) src += idx[k] * stride[R - 1 - k];
            memcpy((char *)r->data + (size_t)f * es, (char *)a->data + (size_t)src * es, es);
            for (int k = R - 1; k >= 0; k--) {
                if (++idx[k] < dims[k]) break;
                idx[k] = 0;
            }
        }
    }
    retain_children(r);
    return r;
}

/* data ⥊ dims: the elements of `data` (flat, repeated as needed) in a new shape */
static mim_val *reshape(mim_val *a, mim_val *b) {
    if (a->dtype == MIM_OBJ || a->dtype == MIM_MAP || a->dtype == MIM_FN)
        mim_panic("⥊ (reshape) works on arrays of numbers, bools, characters and strings");
    if (IS_FLOAT(b->dtype) || IS_HANDLES(b) || b->rank > 1) mim_panic("⥊ (reshape): the new shape must be a list of integers, e.g. [2 3]");
    int R = b->rank == 0 ? 1 : (int)b->len;
    if (R == 0) mim_panic("⥊ (reshape): the shape needs at least one dimension");
    if (R > 16) mim_panic("⥊ (reshape): at most 16 dimensions");
    int64_t dims[16];
    for (int k = 0; k < R; k++) {
        dims[k] = geti(b, b->rank == 0 ? 0 : k);
        if (dims[k] < 0) mim_panic("⥊ (reshape): negative dimension");
    }
    mim_val *r = alloc_shaped(a->dtype, R, dims);
    if (r->len == 0) return r;
    int64_t n = a->rank == 0 ? 1 : a->len;
    if (n == 0) mim_panic("⥊ (reshape): cannot fill a shape from an empty array");
    size_t es = elsize(a->dtype);
    if (n >= r->len) {
        memcpy(r->data, a->data, (size_t)r->len * es);
    } else {
        for (int64_t f = 0; f < r->len; f += n) {
            int64_t m = r->len - f < n ? r->len - f : n;
            memcpy((char *)r->data + (size_t)f * es, a->data, (size_t)m * es);
        }
    }
    retain_children(r);
    return r;
}

/* a ⊠ b: matrix product. Vectors act as a row (left) or a column (right);
 * two vectors give their dot product. Either matrix may be read transposed
 * in place (`⍉ a ⊠ b`, `a ⊠ ⍉ b`): its strides swapped, never copied. */
typedef struct { const double *x, *y; double *z; int64_t n, k, m, yrs, ycs, rb, nrb; } mm_f_ctx;
typedef struct { const int64_t *x, *y; int64_t *z; int64_t n, k, m, yrs, ycs, rb, nrb; } mm_i_ctx;

/* The fallback kernel. A task is one 8-column panel of y over a block of
 * rows of x (all of them unless the panels are too few to keep the cores
 * busy); a task packs its panel contiguously (one cache line per step
 * instead of one page) unless the task before it packed the same one, and
 * computes 4×8 tiles of z in registers, each element a sum over p in order
 * (so neither the split nor the transposes change a result). Element (i, p)
 * of x is x[i * XRS + p * XCS] (XRS = k, XCS = 1, or for ⍉ x: 1 and n),
 * (p, j) of y is y[p * yrs + j * ycs]. Copies of the context in locals +
 * `restrict` let the compiler keep everything in vector registers. */
#define MM_MR 4
#define MM_NR 8
#define MM_KERNEL(NAME, CTX, T, MADD, XRS, XCS)                                                    \
    static void NAME(void *vc, int64_t lo, int64_t hi) {                                           \
        const CTX *c = (const CTX *)vc;                                                            \
        const T *restrict x = c->x, *restrict y = c->y;                                            \
        T *restrict z = c->z;                                                                      \
        const int64_t n = c->n, k = c->k, m = c->m, yrs = c->yrs, ycs = c->ycs;                    \
        const int64_t rb = c->rb, nrb = c->nrb;                                                    \
        T *pk = (T *)malloc(sizeof(T) * (size_t)(k ? k : 1) * MM_NR);                              \
        int64_t packed = -1;                                                                       \
        for (int64_t q = lo; q < hi; q++) {                                                        \
            const int64_t panel = q / nrb, i0 = (q % nrb) * rb, i1 = i0 + rb < n ? i0 + rb : n;    \
            const int64_t j0 = panel * MM_NR, w = m - j0 < MM_NR ? m - j0 : MM_NR;                 \
            if (w == MM_NR) {                                                                      \
                if (packed != panel) {                                                             \
                    for (int64_t p = 0; p < k; p++)                                                \
                        for (int cc = 0; cc < MM_NR; cc++) pk[p * MM_NR + cc] = y[p * yrs + (j0 + cc) * ycs]; \
                    packed = panel;                                                                \
                }                                                                                  \
                int64_t i = i0;                                                                    \
                for (; i + MM_MR <= i1; i += MM_MR) {                                              \
                    T acc[MM_MR][MM_NR] = {{0}};                                                   \
                    const T *x0 = x + i * (XRS);                                                   \
                    for (int64_t p = 0; p < k; p++) {                                              \
                        const T *yr = pk + p * MM_NR;                                              \
                        for (int r = 0; r < MM_MR; r++) {                                          \
                            const T xv = x0[r * (XRS) + p * (XCS)];                                \
                            for (int cc = 0; cc < MM_NR; cc++) acc[r][cc] = MADD(acc[r][cc], xv, yr[cc]); \
                        }                                                                          \
                    }                                                                              \
                    for (int r = 0; r < MM_MR; r++)                                                \
                        for (int cc = 0; cc < MM_NR; cc++) z[(i + r) * m + j0 + cc] = acc[r][cc];  \
                }                                                                                  \
                for (; i < i1; i++) {                                                              \
                    T acc[MM_NR] = {0};                                                            \
                    for (int64_t p = 0; p < k; p++)                                                \
                        for (int cc = 0; cc < MM_NR; cc++) acc[cc] = MADD(acc[cc], x[i * (XRS) + p * (XCS)], pk[p * MM_NR + cc]); \
                    for (int cc = 0; cc < MM_NR; cc++) z[i * m + j0 + cc] = acc[cc];               \
                }                                                                                  \
            } else { /* the last, narrower panel */                                                \
                for (int64_t i = i0; i < i1; i++)                                                  \
                    for (int64_t j = j0; j < m; j++) {                                             \
                        T a = 0;                                                                   \
                        /* one multiply-add at a time, as the tiles do (a                          \
                         * vectorised in-order sum, which a transposed y                           \
                         * would get, multiplies and adds apart) */                                \
                        _Pragma("clang loop vectorize(disable)")                                   \
                        for (int64_t p = 0; p < k; p++) a = MADD(a, x[i * (XRS) + p * (XCS)], y[p * yrs + j * ycs]); \
                        z[i * m + j] = a;                                                          \
                    }                                                                              \
            }                                                                                      \
        }                                                                                          \
        free(pk);                                                                                  \
    }

#define MADD_F(a, x, y) ((a) + (x) * (y))
#define MADD_I(a, x, y) ((int64_t)((uint64_t)(a) + (uint64_t)(x) * (uint64_t)(y)))
MM_KERNEL(mm_f_range, mm_f_ctx, double, MADD_F, k, 1)
MM_KERNEL(mm_i_range, mm_i_ctx, int64_t, MADD_I, k, 1)
MM_KERNEL(mm_f_range_t, mm_f_ctx, double, MADD_F, 1, n)
MM_KERNEL(mm_i_range_t, mm_i_ctx, int64_t, MADD_I, 1, n)

#ifdef MIM_DLBLAS
typedef void (*dgemm_fn)(int, int, int, int, int, int, double, const double *, int, const double *, int, double, double *, int);
static dgemm_fn blas_dgemm(void) {
    static dgemm_fn fn;
    static int tried;
    if (__atomic_load_n(&tried, __ATOMIC_ACQUIRE)) return fn;
    if (!getenv("MIMIC_NO_BLAS")) {
        const char *libs[] = {
#ifdef __APPLE__
            "/System/Library/Frameworks/Accelerate.framework/Accelerate",
#else
            "libopenblas.so.0", "libopenblas.so", "libblis.so.4",
#endif
            NULL};
        for (int i = 0; libs[i] && !fn; i++) {
            void *h = dlopen(libs[i], RTLD_LAZY | RTLD_LOCAL);
            if (h) fn = (dgemm_fn)dlsym(h, "cblas_dgemm");
        }
    }
    __atomic_store_n(&tried, 1, __ATOMIC_RELEASE);
    return fn;
}

/* cblas_sgemm, from the same library */
typedef void (*sgemm_fn)(int, int, int, int, int, int, float, const float *, int, const float *, int, float, float *, int);
static sgemm_fn blas_sgemm(void) {
    static sgemm_fn fn;
    static int tried;
    if (__atomic_load_n(&tried, __ATOMIC_ACQUIRE)) return fn;
    if (!getenv("MIMIC_NO_BLAS")) {
        const char *libs[] = {
#ifdef __APPLE__
            "/System/Library/Frameworks/Accelerate.framework/Accelerate",
#else
            "libopenblas.so.0", "libopenblas.so", "libblis.so.4",
#endif
            NULL};
        for (int i = 0; libs[i] && !fn; i++) {
            void *h = dlopen(libs[i], RTLD_LAZY | RTLD_LOCAL);
            if (h) fn = (sgemm_fn)dlsym(h, "cblas_sgemm");
        }
    }
    __atomic_store_n(&tried, 1, __ATOMIC_RELEASE);
    return fn;
}
#endif

/* the elements of v as a dense f64 or i64 buffer (borrowed when already so) */
static void *dense(const mim_val *v, int as_f64, int *owned) {
    int native = as_f64 ? v->dtype == MIM_F64 : v->dtype == MIM_I64;
    *owned = !native;
    if (native) return (void *)v->data;
    void *buf = malloc((size_t)(v->len ? v->len : 1) * 8);
    for (int64_t i = 0; i < v->len; i++) {
        if (as_f64) ((double *)buf)[i] = getf(v, i);
        else ((int64_t *)buf)[i] = geti(v, i);
    }
    return buf;
}

static mim_val *cplx_matmul(const mim_val *a, const mim_val *b, int64_t n, int64_t k, int64_t m);
/* a list of rows of numbers as a matrix of their shape (i64 when every
 * row is, else f64; complex rows of c128), or NULL when it is not one */
static mim_val *rows_matrix(const mim_val *v) {
    if (v->dtype != MIM_BOXED || v->rank != 1 || v->len == 0) return NULL;
    mim_val *const *rows = (mim_val *const *)v->data;
    int64_t n = v->len, k = rows[0] ? rows[0]->len : 0;
    int ints = 1, cplx = 0;
    for (int64_t i = 0; i < n; i++) {
        const mim_val *row = rows[i];
        if (!row || row->rank != 1 || row->len != k || !(IS_NUMDT(row->dtype) || IS_CPLX(row->dtype))) return NULL;
        if (row->dtype != MIM_I64) ints = 0;
        if (IS_CPLX(row->dtype)) cplx = 1;
    }
    int64_t dims[2] = {n, k};
    mim_val *m = alloc_shaped(cplx ? MIM_C128 : ints ? MIM_I64 : MIM_F64, 2, dims);
    for (int64_t i = 0; i < n; i++)
        for (int64_t j = 0; j < k; j++) {
            if (cplx) {
                double re, im;
                getc2(rows[i], j, &re, &im);
                setc2(m, i * k + j, re, im);
            } else if (ints) ((int64_t *)m->data)[i * k + j] = ((const int64_t *)rows[i]->data)[j];
            else ((double *)m->data)[i * k + j] = getf(rows[i], j);
        }
    return m;
}

/* a matrix as a list of its rows */
static mim_val *matrix_rows(const mim_val *m) {
    int64_t n = dim_of(m, 0), k = dim_of(m, 1);
    size_t es = elsize(m->dtype);
    mim_val *v = alloc(MIM_BOXED, 1, n);
    for (int64_t i = 0; i < n; i++) {
        mim_val *row = alloc(m->dtype, 1, k);
        if (k) memcpy(row->data, m->data + (size_t)(i * k) * es, (size_t)k * es);
        ((mim_val **)v->data)[i] = row;
    }
    return v;
}

/* op(a) ⊠ op(b), op ⍉ for the operands flagged in t (1: a, 2: b) */
static mim_val *matmul_t(mim_val *a, mim_val *b, int t);
static mim_val *matmul(mim_val *a, mim_val *b) { return matmul_t(a, b, 0); }

/* a matrix of numbers the kernel and BLAS can read transposed in place */
static int plain_matrix(const mim_val *v) { return v->rank == 2 && IS_NUMDT(v->dtype); }

static mim_val *matmul_t(mim_val *a, mim_val *b, int t) {
    /* ⍉ of a vector is the vector */
    if ((t & 1) && a->rank < 2) t &= ~1;
    if ((t & 2) && b->rank < 2) t &= ~2;
    int ta = t & 1, tb = (t >> 1) & 1;
    /* anything else read transposed (rows, complex, a mismatch to report
     * in the transposed shapes): transposed first, as `⍉` alone does */
    if (t) {
        int other = (ta && !plain_matrix(a)) || (tb && !plain_matrix(b)) || IS_CPLX(a->dtype) || IS_CPLX(b->dtype) || !(plain_matrix(a) || (a->rank == 1 && IS_NUMDT(a->dtype))) || !(plain_matrix(b) || (b->rank == 1 && IS_NUMDT(b->dtype)));
        if (!other) {
            int64_t ka = a->rank == 2 ? dim_of(a, ta ? 0 : 1) : a->len, kb = b->rank == 2 ? dim_of(b, tb ? 1 : 0) : b->len;
            other = ka != kb;
        }
        if (other) {
            mim_val *ra = ta ? transpose(a) : a, *rb = tb ? transpose(b) : b;
            mim_val *p = matmul_t(ra, rb, 0);
            if (ta) mim_release(ra);
            if (tb) mim_release(rb);
            return p;
        }
    }
    /* lists of rows (`a +∙× b` whose shapes were known only when the
     * program ran): as matrices, and the product as rows again */
    mim_val *ra = rows_matrix(a), *rb = rows_matrix(b);
    if (ra || rb) {
        mim_val *p = matmul(ra ? ra : a, rb ? rb : b);
        if (ra) mim_release(ra);
        if (rb) mim_release(rb);
        if (p->rank != 2) return p;
        mim_val *rows = matrix_rows(p);
        mim_release(p);
        return rows;
    }
    if (IS_HANDLES(a) || IS_HANDLES(b) || a->dtype == MIM_CHAR || b->dtype == MIM_CHAR)
        mim_panic("⊠ (matmul) works on arrays of numbers");
    if (a->rank == 0 || b->rank == 0 || a->rank > 2 || b->rank > 2) mim_panic("⊠ (matmul) multiplies vectors and matrices");
    /* x is n × k, y k × m, as read (a transposed one stored k × n, m × k) */
    int64_t n = a->rank == 2 ? dim_of(a, ta) : 1, k = a->rank == 2 ? dim_of(a, 1 - ta) : a->len;
    int64_t k2 = b->rank == 2 ? dim_of(b, tb) : b->len, m = b->rank == 2 ? dim_of(b, 1 - tb) : 1;
    if (k != k2) {
        char buf[200], sa[80], sb[80];
        fmt_shape(sa, sizeof sa, a);
        fmt_shape(sb, sizeof sb, b);
        snprintf(buf, sizeof buf, "⊠ (matmul): shapes %s and %s do not fit (%lld columns vs %lld rows)", sa, sb, (long long)k, (long long)k2);
        mim_panic(buf);
    }
    if (IS_CPLX(a->dtype) || IS_CPLX(b->dtype)) return cplx_matmul(a, b, n, k, m); /* complex: row by column, in order */
    /* floats when either side is f64 or f32 (an f32 matrix was taken for
     * integers and its fractions dropped); f32 times f32 gives f32 */
    int f = IS_FLOAT(a->dtype) || IS_FLOAT(b->dtype);
    int f32 = a->dtype == MIM_F32 && b->dtype == MIM_F32;
    int64_t dims[2];
    int R = 0;
    if (a->rank == 2) dims[R++] = n;
    if (b->rank == 2) dims[R++] = m;
#ifdef MIM_DLBLAS
    /* BLAS row-major arguments: 111 = as stored, 112 = transposed; the
     * leading dimension is the stored row's length */
    int bta = ta ? 112 : 111, btb = tb ? 112 : 111, lda = (int)(ta ? n : k), ldb = (int)(tb ? k : m);
    /* large f32 products: the platform BLAS in f32 (on Apple: the matrix units) */
    if (f32 && n * k * m >= 32768 && n < INT32_MAX && k < INT32_MAX && m < INT32_MAX) {
        sgemm_fn g = blas_sgemm();
        if (g) {
            mim_val *r = R == 0 ? alloc(MIM_F32, 0, 1) : alloc_shaped(MIM_F32, R, dims);
            g(101, bta, btb, (int)n, (int)m, (int)k, 1.0f, (const float *)a->data, lda, (const float *)b->data, ldb, 0.0f, (float *)r->data, (int)m);
            return r;
        }
    }
#endif
    int oa, ob;
    void *x = dense(a, f, &oa), *y = dense(b, f, &ob);
    /* result shape: [n m], dropping the axes that came from vectors */
    mim_val *r = R == 0 ? alloc(f ? MIM_F64 : MIM_I64, 0, 1) : alloc_shaped(f ? MIM_F64 : MIM_I64, R, dims);
    int done = 0;
#ifdef MIM_DLBLAS
    /* large float products: the platform BLAS (on Apple: the matrix units) */
    if (f && n * k * m >= 32768 && n < INT32_MAX && k < INT32_MAX && m < INT32_MAX) {
        dgemm_fn g = blas_dgemm();
        if (g) {
            g(101, bta, btb, (int)n, (int)m, (int)k, 1.0, (const double *)x, lda, (const double *)y, ldb, 0.0, (double *)r->data, (int)m);
            done = 1;
        }
    }
#endif
    if (!done) {
        /* Tasks are an 8-column panel over a block of rows; chunks of
         * about 256k multiply-adds (up to 8 a core; a smaller product runs
         * on one). The rows are split only when the panels are fewer than
         * the chunks (a product with few columns, or a mid-size one on many
         * cores: split by panels alone, 128 × 128 × 16 made 2 tasks and
         * kept 2 cores busy), in blocks of 16 rows or more, so packing a
         * panel again for each stays cheap. */
        int64_t panels = (m + MM_NR - 1) / MM_NR, work = n * k * m;
        int64_t chunks = 1;
        if (g_nthreads > 1) {
            chunks = (work + 262143) / 262144;
            if (chunks > 8 * (int64_t)g_nthreads) chunks = 8 * (int64_t)g_nthreads;
            if (chunks < 1) chunks = 1; /* (an empty product) */
        }
        int64_t nrb = 1;
        if (panels < chunks) {
            nrb = (chunks + panels - 1) / panels;
            if (nrb > n / 16) nrb = n / 16;
            if (nrb < 1) nrb = 1;
        }
        int64_t rb = (n + nrb - 1) / nrb;
        rb = (rb + MM_MR - 1) / MM_MR * MM_MR;
        if (rb < 1) rb = 1;
        nrb = (n + rb - 1) / rb;
        if (nrb < 1) nrb = 1;
        int64_t tasks = panels * nrb, grain = (tasks + chunks - 1) / chunks;
        if (grain < 1) grain = 1;
        /* (p, j) of y: y[p * m + j], or of ⍉ y (stored m × k): y[j * k + p] */
        int64_t yrs = tb ? 1 : m, ycs = tb ? k : 1;
        if (f) {
            mm_f_ctx c = {(const double *)x, (const double *)y, (double *)r->data, n, k, m, yrs, ycs, rb, nrb};
            parallel_for_grain(tasks, grain, ta ? mm_f_range_t : mm_f_range, &c);
        } else {
            mm_i_ctx c = {(const int64_t *)x, (const int64_t *)y, (int64_t *)r->data, n, k, m, yrs, ycs, rb, nrb};
            parallel_for_grain(tasks, grain, ta ? mm_i_range_t : mm_i_range, &c);
        }
    }
    if (oa) free(x);
    if (ob) free(y);
    if (f32) {
        /* computed in f64, rounded once to f32 */
        mim_val *r32 = R == 0 ? alloc(MIM_F32, 0, 1) : alloc_shaped(MIM_F32, R, dims);
        for (int64_t i = 0; i < r->len; i++) ((float *)r32->data)[i] = (float)((double *)r->data)[i];
        mim_release(r);
        return r32;
    }
    return r;
}

/* op(a) ⊠ op(b) (`⍉ a ⊠ b`, `a ⊠ ⍉ b`, `⍉ a ⊠ ⍉ b`): t 1 reads a
 * transposed, 2 b, 3 both; the operands borrowed, as mim_prim2's */
mim_val *mim_matmul_t(mim_val *a, mim_val *b, int32_t t) { return matmul_t(a, b, t & 3); }

/* +/ ×/ ⌈/ ⌊/ of a list of integers (or bytes, or truth values) to a
 * number in a register: a short one reduced right here, nothing boxed (`all`
 * of 9 truth values); the rest as ⌿ would, unboxed after */
/* The bytes in [lo, hi] (hi - lo < 256) among b[0 … n): 16 compared at once,
 * counted in byte lanes emptied before they can overflow */
typedef uint8_t mim_u8x16 __attribute__((vector_size(16)));
static int64_t count_byte_range(const uint8_t *b, int64_t n, uint8_t lo, uint8_t width) {
    int64_t s = 0, i = 0;
    mim_u8x16 vlo, vw;
    memset(&vlo, lo, 16);
    memset(&vw, width, 16);
    while (i + 16 <= n) {
        mim_u8x16 acc = {0};
        int64_t lim = i + 16 * 255 < n ? i + 16 * 255 : n;
        for (; i + 16 <= lim; i += 16) {
            mim_u8x16 x;
            memcpy(&x, b + i, 16);
            acc -= (mim_u8x16)((mim_u8x16)(x - vlo) <= vw);
        }
        for (int j = 0; j < 16; j++) s += acc[j];
    }
    for (; i < n; i++) s += (uint8_t)(b[i] - lo) <= width;
    return s;
}

/* count(b, f) over bytes with f's answer for each byte in tab (0 or 1):
 * the bytes f holds for, when they are one range (`c == k`, `c >= 97 and
 * c <= 122`) or all but one range, counted 16 at once; else looked up */
int64_t mim_count_u8_table(const uint8_t *b, int64_t n, const uint8_t *tab) {
    int first = -1, last = -1, runs = 0;
    for (int v = 0; v < 256; v++)
        if (tab[v] && (v == 0 || !tab[v - 1])) runs++;
    for (int v = 0; v < 256; v++)
        if (tab[v]) { if (first < 0) first = v; last = v; }
    if (first < 0) return 0;
    if (runs == 1) return count_byte_range(b, n, (uint8_t)first, (uint8_t)(last - first));
    /* true at both ends, false in one range between: n less that range */
    if (runs == 2 && tab[0] && tab[255]) {
        int lo = 0, hi = 255;
        while (tab[lo]) lo++;
        while (tab[hi]) hi--;
        return n - count_byte_range(b, n, (uint8_t)lo, (uint8_t)(hi - lo));
    }
    int64_t s0 = 0, s1 = 0, i = 0;
    for (; i + 2 <= n; i += 2) { s0 += tab[b[i]]; s1 += tab[b[i + 1]]; }
    if (i < n) s0 += tab[b[i]];
    return s0 + s1;
}

int64_t mim_reduce_i64(int32_t prim, mim_val *a) {
    need(a, "primitive");
    if (a->rank == 1 && !IS_HANDLES(a) && !IS_FLOAT(a->dtype) && !IS_SIZED(a->dtype)) {
        if (a->len == 0 && (prim == P_SUM || prim == P_PRODUCT)) return prim == P_SUM ? 0 : 1;
        if (a->len > 0 && nchunks_of(a->len) == 1) {
            int64_t acc;
            reduce_ctx c = {prim, a, NULL, &acc};
            reduce_range(&c, 0, a->len);
            return acc;
        }
    }
    mim_val *r = reduce(prim, a);
    int64_t v = geti(r, 0);
    mim_release(r);
    return v;
}

mim_val *mim_prim1(int32_t prim, mim_val *a) {
    if (prim == P_PRINT) {
        print_val(a);
        putchar('\n');
        return NULL;
    }
    need(a, "primitive");
    switch (prim) {
    case P_IOTA: {
        if (a->rank != 0 || IS_FLOAT(a->dtype)) mim_panic("⍳ (iota) expects an integer scalar");
        int64_t n = geti(a, 0);
        if (n < 0) mim_panic("⍳ (iota) of a negative number");
        mim_val *r = alloc(MIM_I64, 1, n);
        parallel_for(n, iota_range, r->data);
        return r;
    }
    case P_SHAPE: {
        if (a->rank == 0) return alloc(MIM_I64, 1, 0);
        if (a->rank >= 2) {
            mim_val *r = alloc(MIM_I64, 1, a->rank);
            memcpy(r->data, SHAPE(a), sizeof(int64_t) * (size_t)a->rank);
            return r;
        }
        mim_val *r = alloc(MIM_I64, 1, 1);
        ((int64_t *)r->data)[0] = a->len;
        return r;
    }
    case P_REVERSE: {
        if (a->rank == 0) { mim_retain(a); return a; }
        if (a->rank >= 2) { /* reverse the rows (leading axis) */
            int64_t n = dim_of(a, 0), cell = a->len / (n ? n : 1);
            mim_val *r = alloc_like(a->dtype, a);
            size_t cb = (size_t)cell * elsize(a->dtype);
            for (int64_t i = 0; i < n; i++) memcpy((char *)r->data + (size_t)i * cb, (char *)a->data + (size_t)(n - 1 - i) * cb, cb);
            retain_children(r);
            return r;
        }
        mim_val *r = alloc(a->dtype, 1, a->len);
        size_t es = elsize(a->dtype);
        for (int64_t i = 0; i < a->len; i++)
            memcpy((char *)r->data + i * es, (char *)a->data + (a->len - 1 - i) * es, es);
        retain_children(r);
        return r;
    }
    case P_SUM:
    case P_PRODUCT:
    case P_MAX:
    case P_MIN: return reduce(prim, a);
    case P_LEN:
        if (a->dtype == MIM_MAP) return mim_int(((const int64_t *)(const void *)a->desc)[0]);
        return mim_int(a->rank == 0 ? 1 : dim_of(a, 0)); /* the leading axis */
    case P_TRANSPOSE: return transpose(a);
    }
    mim_panic("unknown monadic primitive");
    return NULL;
}

mim_val *mim_prim2(int32_t prim, mim_val *a, mim_val *b) {
    need(a, "primitive");
    need(b, "primitive");
    switch (prim) {
    case P_TAKE:
    case P_DROP: {
        /* the count on either side, as the compiled forms take it: `2 ↑ xs`
         * (a list of records came here with its count on the left and
         * stopped with "the count must be an integer") */
        if (a->rank == 0 && b->rank != 0) {
            mim_val *t = a;
            a = b;
            b = t;
        }
        if (b->rank != 0 || IS_FLOAT(b->dtype) || IS_HANDLES(b)) mim_panic("take/drop: the count must be an integer");
        if (a->rank == 0) mim_panic("take/drop expects a vector on the left");
        int64_t n = geti(b, 0), len = dim_of(a, 0);
        int64_t k = count_size(n);
        if (k > len) k = len;
        if (a->rank >= 2) { /* rows */
            if (prim == P_TAKE) return n >= 0 ? slice_rows(a, 0, k) : slice_rows(a, len - k, k);
            return n >= 0 ? slice_rows(a, k, len - k) : slice_rows(a, 0, len - k);
        }
        if (prim == P_TAKE) return n >= 0 ? slice(a, 0, k) : slice(a, len - k, k);
        return n >= 0 ? slice(a, k, len - k) : slice(a, 0, len - k);
    }
    case P_RESHAPE: return reshape(a, b);
    case P_MATMUL: return matmul(a, b);
    case P_RANGE: {
        if (a->rank != 0 || b->rank != 0 || IS_FLOAT(a->dtype) || IS_FLOAT(b->dtype))
            mim_panic("‥ (range) expects two integer scalars");
        int64_t lo = geti(a, 0), hi = geti(b, 0), n = hi > lo ? hi - lo : 0;
        mim_val *r = alloc(MIM_I64, 1, n);
        for (int64_t i = 0; i < n; i++) ((int64_t *)r->data)[i] = lo + i;
        return r;
    }
    case P_KEEP: {
        if (a->rank == 0 || b->rank == 0) mim_panic("⌿ (keep) expects two vectors");
        if (a->rank >= 2 || b->rank >= 2) mim_panic("⌿ (keep) works on vectors; select rows with indexing or ↑ ↓");
        if (a->len != b->len) mim_panic("⌿ (keep): length mismatch");
        int64_t total = 0;
        for (int64_t i = 0; i < b->len; i++) {
            int64_t c = geti(b, i);
            if (c < 0) mim_panic("⌿ (keep): negative count");
            total += c;
        }
        mim_val *r = alloc(a->dtype, 1, total);
        size_t es = elsize(a->dtype);
        int64_t o = 0, m = a->len;
        /* counts read as their kind, each element stored as its size: a
         * copy of an element whose size is known only when running was a
         * call to memmove (rle's decoding: a million runs, 8 million bytes) */
#define KEEP_LOOP(T, COUNT)                                                     \
    do {                                                                        \
        const T *src = (const T *)a->data;                                      \
        T *dst = (T *)r->data;                                                  \
        for (int64_t i = 0; i < m; i++) {                                       \
            T x = src[i];                                                       \
            for (int64_t c = (COUNT); c > 0; c--) dst[o++] = x;                 \
        }                                                                       \
    } while (0)
#define KEEP_BY(T)                                                              \
    do {                                                                        \
        if (b->dtype == MIM_I64) KEEP_LOOP(T, ((const int64_t *)b->data)[i]);   \
        else if (b->dtype == MIM_BOOL || b->dtype == MIM_U8)                    \
            KEEP_LOOP(T, ((const uint8_t *)b->data)[i]);                        \
        else KEEP_LOOP(T, geti(b, i));                                          \
    } while (0)
        if (es == 8) KEEP_BY(uint64_t);
        else if (es == 4) KEEP_BY(uint32_t);
        else if (es == 1) KEEP_BY(uint8_t);
        else
            for (int64_t i = 0; i < m; i++)
                for (int64_t c = geti(b, i); c > 0; c--, o++)
                    memcpy((char *)r->data + o * es, (char *)a->data + i * es, es);
#undef KEEP_BY
#undef KEEP_LOOP
        retain_children(r);
        return r;
    }
    }
    mim_panic("unknown dyadic primitive");
    return NULL;
}

/* ==== each =============================================================== */

static mim_val *cplx_at(const mim_val *xs, int64_t i);
static mim_val *scalar_at(const mim_val *xs, int64_t i) {
    MEMCHECK(xs, "read");
    switch (xs->dtype) {
    case MIM_OBJ: return slot_get(xs, i);
    case MIM_BOXED: {
        mim_val *e = ((mim_val **)xs->data)[i];
        mim_retain(e);
        return e;
    }
    case MIM_F64: return mim_float(getf(xs, i));
    case MIM_F32: return mim_float32(getf(xs, i));
    case MIM_I32: return mim_int32(geti(xs, i));
    case MIM_I8:
    case MIM_I16:
    case MIM_U16:
    case MIM_U32:
    case MIM_U64: return mim_intk(xs->dtype, geti(xs, i));
    case MIM_C128:
    case MIM_C64: return cplx_at(xs, i);
    case MIM_BOOL: return mim_bool(geti(xs, i));
    case MIM_CHAR: {
        mim_val *v = alloc(MIM_CHAR, 0, 1);
        ((uint8_t *)v->data)[0] = (uint8_t)geti(xs, i);
        return v;
    }
    default: return mim_int(geti(xs, i));
    }
}

typedef struct {
    const mim_val *xs;
    mim_fn1 f;
    mim_val **out;
} each_ctx;

static void each_range(void *vc, int64_t lo, int64_t hi) {
    each_ctx *c = (each_ctx *)vc;
    if (c->xs->dtype == MIM_BOXED) { /* handles: lent to f as they are */
        mim_val **h = (mim_val **)c->xs->data;
        for (int64_t i = lo; i < hi; i++) c->out[i] = c->f(h[i]);
        return;
    }
    for (int64_t i = lo; i < hi; i++) {
        mim_val *e = scalar_at(c->xs, i);
        mim_val *r = c->f(e);
        mim_release(e);
        c->out[i] = r;
    }
}

static mim_val *list_take(int64_t n, mim_val **xs);

/* `pure` functions (no print / FFI, transitively — decided by the compiler)
 * run in parallel; impure ones run in order on the calling thread. */
/* `pure` of the ¨ entry points: 0 in order; 1 a pure function (spread over
 * the cores); 2 effects that may overlap, such as waiting on the network:
 * each element is a task of its own on the event loop, so thousands can wait
 * at once (on the cores when there is no event loop). In mimic_io.c. */
static int run_on_loop(int64_t n, void (*range)(void *, int64_t, int64_t), void *ctx);

mim_val *mim_each(mim_val *xs, mim_fn1 f, int32_t pure) {
    need(xs, "¨ (each)");
    if (xs->rank == 0) return f(xs);
    int64_t n = xs->len;
    if (n == 0) return alloc(MIM_I64, 1, 0);
    mim_val **tmp = (mim_val **)malloc(sizeof(mim_val *) * (size_t)n);
    each_ctx c = {xs, f, tmp};
    if (pure == 2 && n > 1 && run_on_loop(n, each_range, &c)) {
    } else if (pure) each_par(n, each_range, &c, (void *)f);
    else each_range(&c, 0, n);
    /* a function run for its effects only: `xs ¨ (x => chan::close(x))` is () */
    int64_t units = 0;
    for (int64_t i = 0; i < n; i++) units += tmp[i] == NULL;
    if (units) {
        for (int64_t i = 0; i < n; i++) mim_release(tmp[i]);
        free(tmp);
        if (units != n) mim_panic("¨ (each): the function returned a value for some elements and nothing for others");
        return NULL;
    }
    mim_val *r = list_take(n, tmp); /* the results move in */
    free(tmp);
    if (xs->rank >= 2) set_shape(r, xs->rank, SHAPE(xs)); /* ¨ keeps the shape */
    return r;
}

/* `xs ¨ f` where f builds part of a screen (a pure function of the
 * element: the compiler decides): the results of the last run at this call
 * site are kept, and an element that is the very same value as then gets
 * its old result again instead of a new call. Values never change, and the
 * kept elements stay alive (so their addresses cannot be reused by other
 * values): the same address means the same value. Rows of a list whose
 * data did not change are not built again, and ui::diff skips them. */
typedef struct memo_tab {
    int64_t cap; /* a power of two; 0 = empty */
    mim_val **key, **val;
    mim_val *fn; /* the closure that made them (its captures), or NULL */
} memo_tab;

static inline uint64_t memo_hash(const void *p) {
    uint64_t x = (uint64_t)(uintptr_t)p >> 4;
    x *= 0x9E3779B97F4A7C15ULL;
    return x ^ (x >> 29);
}

static mim_val *memo_find(const memo_tab *t, const mim_val *k) {
    if (!t || !t->cap) return NULL;
    uint64_t m = (uint64_t)t->cap - 1;
    for (uint64_t i = memo_hash(k) & m;; i = (i + 1) & m) {
        if (t->key[i] == k) return t->val[i];
        if (!t->key[i]) return NULL;
    }
}

static void memo_free(memo_tab *t) {
    if (!t) return;
    for (int64_t i = 0; i < t->cap; i++)
        if (t->key[i]) {
            mim_release(t->key[i]);
            mim_release(t->val[i]);
        }
    free(t->key);
    free(t->val);
    mim_release(t->fn);
    free(t);
}

/* every call site's slot, to release what they keep at exit */
static void **g_memo_sites[1024];
static int32_t g_memo_nsites = 0, g_memo_lock = 0;

static void memo_register(void **site) {
    while (__atomic_exchange_n(&g_memo_lock, 1, __ATOMIC_ACQUIRE)) {
    }
    int known = 0;
    for (int i = 0; i < g_memo_nsites; i++) known |= g_memo_sites[i] == site;
    if (!known && g_memo_nsites < 1024) g_memo_sites[g_memo_nsites++] = site;
    __atomic_store_n(&g_memo_lock, 0, __ATOMIC_RELEASE);
}

static void memo_release_all(void) {
    for (int i = 0; i < g_memo_nsites; i++) memo_free((memo_tab *)__atomic_exchange_n(g_memo_sites[i], NULL, __ATOMIC_ACQ_REL));
}

typedef struct {
    mim_val **in;
    mim_fn1 f;
    mim_val *closure; /* instead of f */
    mim_val **out;
    const memo_tab *old;
} memo_ctx;

static void memo_range(void *vc, int64_t lo, int64_t hi) {
    memo_ctx *c = (memo_ctx *)vc;
    for (int64_t i = lo; i < hi; i++) {
        mim_val *r = memo_find(c->old, c->in[i]);
        if (r) {
            mim_retain(r);
            c->out[i] = r;
        } else {
            c->out[i] = c->closure ? mim_call(c->closure, 1, &c->in[i]) : c->f(c->in[i]);
        }
    }
}

/* The same value for a capture: the same object, an equal number, or the
 * same text. */
static int memo_same(const mim_val *a, const mim_val *b) {
    if (a == b) return 1;
    if (!a || !b) return 0;
    if (a->rank == 0 && b->rank == 0 && !IS_HANDLES(a) && !IS_HANDLES(b) && a->dtype != MIM_CHAR && b->dtype != MIM_CHAR) return (int)mim_equal(a, b);
    if (a->dtype == MIM_CHAR && b->dtype == MIM_CHAR && a->rank == 1 && b->rank == 1)
        return a->len == b->len && memcmp(a->data, b->data, (size_t)a->len) == 0;
    return 0;
}

/* Does closure f capture the same values as the one that made `old`? */
static int memo_same_closure(const memo_tab *old, const mim_val *f) {
    const mim_val *g = old->fn;
    if (!f || !g) return f == g;
    if (FN_DESC(f)->code != FN_DESC(g)->code || f->len != g->len) return 0;
    for (int64_t i = 0; i < f->len; i++)
        if (!memo_same(((mim_val *const *)f->data)[i], ((mim_val *const *)g->data)[i])) return 0;
    return 1;
}

static mim_val *each_memo_run(mim_val *xs, mim_fn1 f, mim_val *closure, int32_t pure, void **site);
/* (mimic_own.c) */
static int each_worth_sharing(int64_t spent, int64_t done, int64_t left);

mim_val *mim_each_fn(mim_val *xs, mim_val *f);

mim_val *mim_each_memo(mim_val *xs, mim_fn1 f, int32_t pure, void **site) {
    need(xs, "¨ (each)");
    if (xs->dtype != MIM_BOXED || xs->rank != 1 || xs->len == 0) return mim_each(xs, f, pure);
    return each_memo_run(xs, f, NULL, pure, site);
}

/* The same with a closure (a lambda that captures): the kept rows count
 * only while it captures the same values. */
mim_val *mim_each_fn_memo(mim_val *xs, mim_val *f, void **site) {
    need(xs, "¨ (each)");
    need(f, "¨ (each)");
    if (xs->dtype != MIM_BOXED || xs->rank != 1 || xs->len == 0 || f->dtype != MIM_FN || FN_DESC(f)->pure != 1) return mim_each_fn(xs, f);
    return each_memo_run(xs, NULL, f, 1, site);
}

static mim_val *each_memo_run(mim_val *xs, mim_fn1 f, mim_val *closure, int32_t pure, void **site) {
    int64_t n = xs->len;
    memo_register(site);
    memo_tab *old = (memo_tab *)__atomic_exchange_n(site, NULL, __ATOMIC_ACQ_REL);
    mim_val **tmp = (mim_val **)malloc(sizeof(mim_val *) * (size_t)n);
    /* rows made with other captures do not count */
    memo_ctx c = {(mim_val **)xs->data, f, closure, tmp, old && memo_same_closure(old, closure) ? old : NULL};
    if (pure) parallel_for_grain(n, fine_grain(n), memo_range, &c);
    else memo_range(&c, 0, n);
    for (int64_t i = 0; i < n; i++)
        if (!tmp[i]) { /* a function run for its effects: nothing to keep */
            memo_free(old);
            for (int64_t k = 0; k < n; k++) mim_release(tmp[k]);
            free(tmp);
            mim_panic("¨ (each): a function that builds a screen returned nothing");
        }
    /* this run's elements and results, for the next run */
    memo_tab *t = (memo_tab *)calloc(1, sizeof(memo_tab));
    int64_t cap = 16;
    while (cap < 2 * n) cap *= 2;
    t->cap = cap;
    t->fn = closure;
    mim_retain(closure);
    t->key = (mim_val **)calloc((size_t)cap, sizeof(mim_val *));
    t->val = (mim_val **)calloc((size_t)cap, sizeof(mim_val *));
    for (int64_t i = 0; i < n; i++) {
        mim_val *k = c.in[i];
        uint64_t m = (uint64_t)cap - 1, j = memo_hash(k) & m;
        while (t->key[j] && t->key[j] != k) j = (j + 1) & m;
        if (t->key[j]) continue; /* the same element twice: once is enough */
        mim_retain(k);
        mim_retain(tmp[i]);
        t->key[j] = k;
        t->val[j] = tmp[i];
    }
    memo_free(old);
    memo_free((memo_tab *)__atomic_exchange_n(site, t, __ATOMIC_ACQ_REL)); /* (another thread's, if any) */
    mim_val *r = list_take(n, tmp);
    free(tmp);
    return r;
}

/* Are a and b the very same value (not merely equal)? ui::diff skips such
 * subtrees: a row reused by mim_each_memo is unchanged. */
mim_val *mim_std_ui_identical(mim_val *a, mim_val *b) { return mim_bool(a == b); }

/* `xs ¨ f` over a vector of numbers (i64 or f64, as the compiler knows it
 * is): f takes each element's 8 bytes as they are, no box. */
typedef mim_val *(*mim_fn_raw)(int64_t);
typedef struct {
    const int64_t *data;
    mim_fn_raw f;
    mim_val **out;
} each_raw_ctx;

static void each_raw_range(void *vc, int64_t lo, int64_t hi) {
    each_raw_ctx *c = (each_raw_ctx *)vc;
    for (int64_t i = lo; i < hi; i++) c->out[i] = c->f(c->data[i]);
}

mim_val *mim_each_raw(mim_val *xs, mim_fn_raw f, int32_t dt, int32_t pure) {
    need(xs, "¨ (each)");
    if (xs->dtype != dt || xs->rank != 1) mim_panic("internal error: ¨ over numbers of another type");
    int64_t n = xs->len;
    if (n == 0) return alloc(MIM_I64, 1, 0);
    mim_val **tmp = (mim_val **)malloc(sizeof(mim_val *) * (size_t)n);
    each_raw_ctx c = {(const int64_t *)xs->data, f, tmp};
    if (pure == 2 && n > 1 && run_on_loop(n, each_raw_range, &c)) {
    } else if (pure) each_par(n, each_raw_range, &c, (void *)f);
    else each_raw_range(&c, 0, n);
    int64_t units = 0;
    for (int64_t i = 0; i < n; i++) units += tmp[i] == NULL;
    if (units) {
        for (int64_t i = 0; i < n; i++) mim_release(tmp[i]);
        free(tmp);
        if (units != n) mim_panic("¨ (each): the function returned a value for some elements and nothing for others");
        return NULL;
    }
    mim_val *r = list_take(n, tmp);
    free(tmp);
    return r;
}

/* `xs ¨ f` where f takes its element over (it consumes it: owned.rs) and
 * xs is handed over too. A list nothing else holds gives its elements away
 * (f can update them in place) and its block is freed without them;
 * otherwise each element is handed over as a new reference. */
static void each_own_range(void *vc, int64_t lo, int64_t hi) {
    each_ctx *c = (each_ctx *)vc;
    mim_val **h = (mim_val **)c->xs->data;
    for (int64_t i = lo; i < hi; i++) c->out[i] = c->f(h[i]);
}

static void each_lend_range(void *vc, int64_t lo, int64_t hi) {
    each_ctx *c = (each_ctx *)vc;
    for (int64_t i = lo; i < hi; i++) c->out[i] = c->f(scalar_at(c->xs, i));
}

mim_val *mim_each_own(mim_val *xs, mim_fn1 f, int32_t pure) {
    need(xs, "¨ (each)");
    if (xs->rank == 0) return f(xs);
    int64_t n = xs->len;
    if (n == 0) {
        mim_release(xs);
        return alloc(MIM_I64, 1, 0);
    }
    int take = xs->dtype == MIM_BOXED && xs->rank == 1 && __atomic_load_n(&xs->rc, __ATOMIC_ACQUIRE) == 1;
    mim_val **tmp = (mim_val **)malloc(sizeof(mim_val *) * (size_t)n);
    each_ctx c = {xs, f, tmp};
    mim_task run = take ? each_own_range : each_lend_range;
    if (pure == 2 && n > 1 && run_on_loop(n, run, &c)) {
    } else if (pure) each_par(n, run, &c, (void *)f);
    else run(&c, 0, n);
    if (take) {
        free_block(&t_heap, xs); /* the block only: its elements were given away */
    } else {
        mim_release(xs);
    }
    int64_t units = 0;
    for (int64_t i = 0; i < n; i++) units += tmp[i] == NULL;
    if (units) {
        for (int64_t i = 0; i < n; i++) mim_release(tmp[i]);
        free(tmp);
        if (units != n) mim_panic("¨ (each): the function returned a value for some elements and nothing for others");
        return NULL;
    }
    mim_val *r = list_take(n, tmp);
    free(tmp);
    return r;
}

static void recs_retain(int64_t *f, int64_t n, uint64_t raw);
mim_val *mim_recs_new(const mim_desc *d, int64_t n);

/* `xs ¨ f` (a chain of stages, mimic_chain) over records stored flat or
 * into them (MIM_RECS): each element a record made from its fields and
 * handed to f; f's record's fields stored flat, or a list of records
 * made. In place when xs is flat, held once and of the same records. */
typedef struct {
    mim_val *xs;
    mim_fn1 f;
    mim_val **out;       /* a list of records made: the handles */
    int64_t *flat;       /* else the flat fields written */
    const mim_desc *in, *od;
    int own, take;       /* f consumes its record; xs's elements given away */
} each_recs_ctx;

/* n fields copied (a few: a loop, not a call of memcpy) */
static inline void fields_copy(int64_t *d, const int64_t *s, int64_t n) {
    for (int64_t k = 0; k < n; k++) d[k] = s[k];
}

static void each_recs_range(void *vc, int64_t lo, int64_t hi) {
    each_recs_ctx *c = (each_recs_ctx *)vc;
    heap_state *h = &t_heap;
    int64_t inf = c->in ? c->in->nfields : 0, onf = c->od ? c->od->nfields : 0;
    /* (a record f gave back and nothing else holds: the next element's) */
    mim_val *spare = NULL;
    for (int64_t i = lo; i < hi; i++) {
        mim_val *r;
        if (c->in) {
            /* (fields moved out of a list given away, else shared) */
            if (spare) {
                r = spare;
                spare = NULL;
            } else {
                r = alloc(MIM_OBJ, 0, inf);
                r->desc = c->in;
            }
            int64_t *src = (int64_t *)c->xs->data + i * inf;
            fields_copy((int64_t *)r->data, src, inf);
            if (!c->take) recs_retain((int64_t *)r->data, inf, c->in->raw);
        } else {
            r = ((mim_val **)c->xs->data)[i];
            if (!c->take) mim_retain(r);
        }
        /* (f's record is ours; the one lent to it, when it does not take
         * it over, let go after) */
        mim_val *q = c->f(r);
        if (!c->own) mim_release(r);
        if (c->flat) {
            int64_t *d = c->flat + i * onf;
            fields_copy(d, (const int64_t *)q->data, onf);
            if (__atomic_load_n(&q->rc, __ATOMIC_ACQUIRE) == 1) {
                if (c->in == c->od && !spare) spare = q;
                else free_block(h, q);
            } else {
                recs_retain(d, onf, c->od->raw);
                mim_release(q);
            }
        } else {
            c->out[i] = q;
        }
    }
    if (spare) free_block(h, spare);
}

mim_val *mim_each_recs(mim_val *xs, mim_fn1 f, int32_t pure, int32_t own, const mim_desc *od) {
    need(xs, "¨ (each)");
    int flat_in = xs->dtype == MIM_RECS;
    int64_t n = flat_in ? (xs->desc->nfields ? xs->len / xs->desc->nfields : 0) : xs->len;
    int held = __atomic_load_n(&xs->rc, __ATOMIC_ACQUIRE) == 1;
    each_recs_ctx c = {xs, f, NULL, NULL, flat_in ? xs->desc : NULL, od, own, 0};
    mim_val *out;
    if (od && flat_in && held && xs->desc == od) {
        /* in place: each element's fields given to f and f's put back */
        out = xs;
        c.take = 1;
        c.flat = (int64_t *)xs->data;
    } else if (od) {
        out = mim_recs_new(od, n);
        c.flat = (int64_t *)out->data;
        c.take = 0;
    } else {
        out = alloc(MIM_BOXED, 1, n);
        c.out = (mim_val **)out->data;
        c.take = 0;
    }
    if (!flat_in && xs->dtype != MIM_BOXED) mim_panic("internal error: ¨ over records of another kind");
    if (pure && n > 1) each_par(n, each_recs_range, &c, (void *)f);
    else each_recs_range(&c, 0, n);
    if (out != xs) mim_release(xs);
    return out;
}

typedef struct {
    mim_val *xs;
    mim_val *f;
    mim_val **out;
    int64_t base; /* the ranges count from here */
} each_fn_ctx;

/* xs[i] boxed to hand to a function, `last` (the box handed before, or
 * NULL) used again when nothing kept it: a map over a list of numbers
 * makes one box a range, not one an element (chacha20's blocks) */
static mim_val *scalar_again(const mim_val *xs, int64_t i, mim_val *last) {
    if (last && xs->dtype == MIM_I64 && last->dtype == MIM_I64 && last->rank == 0 && __atomic_load_n(&last->rc, __ATOMIC_ACQUIRE) == 1) {
        int64_t x = geti(xs, i);
        if (!(x >= SMALL_INT_MIN && x <= SMALL_INT_MAX && g_small_ints[0])) {
            ((int64_t *)last->data)[0] = x;
            return last;
        }
    }
    if (last) mim_release(last);
    return scalar_at(xs, i);
}

static void each_fn_range(void *vc, int64_t lo, int64_t hi) {
    each_fn_ctx *c = (each_fn_ctx *)vc;
    lo += c->base;
    hi += c->base;
    mim_val *e = NULL;
    for (int64_t i = lo; i < hi; i++) {
        e = scalar_again(c->xs, i, e);
        c->out[i] = mim_call(c->f, 1, &e);
    }
    if (e) mim_release(e);
}

/* `xs ¨ f` with a function value: parallel when the function is pure. */
mim_val *mim_each_fn(mim_val *xs, mim_val *f) {
    need(xs, "¨ (each)");
    if (xs->rank == 0) return mim_call(f, 1, &xs);
    int64_t n = xs->len;
    if (n == 0) return alloc(MIM_I64, 1, 0);
    mim_val **tmp = (mim_val **)malloc(sizeof(mim_val *) * (size_t)n);
    each_fn_ctx c = {xs, f, tmp, 0};
    if (f->dtype == MIM_FN && FN_DESC(f)->pure == 2 && n > 1 && run_on_loop(n, each_fn_range, &c)) {
        /* effects that may overlap (waiting): a task per element */
    } else if (f->dtype == MIM_FN && FN_DESC(f)->pure) {
        /* (timed, and shared out when worth waking the threads, by what
         * the function has cost per element before: each_par) */
        each_par(n, each_fn_range, &c, (void *)FN_DESC(f));
    } else {
        each_fn_range(&c, 0, n);
    }
    /* a function run for its effects only: `xs ¨ (x => chan::close(x))` is () */
    int64_t units = 0;
    for (int64_t i = 0; i < n; i++) units += tmp[i] == NULL;
    if (units) {
        for (int64_t i = 0; i < n; i++) mim_release(tmp[i]);
        free(tmp);
        if (units != n) mim_panic("¨ (each): the function returned a value for some elements and nothing for others");
        return NULL;
    }
    mim_val *r = list_take(n, tmp); /* the results move in */
    free(tmp);
    if (xs->rank >= 2) set_shape(r, xs->rank, SHAPE(xs)); /* ¨ keeps the shape */
    return r;
}

/* bytes::from(flatten(xs ¨ f)), f giving lists of integers: each range of
 * elements writes its lists' numbers as bytes into a buffer of its own,
 * releasing each list as soon as it is written, where the lists were all
 * kept until the last was made (chacha20: 131,072 lists of 64 i64, 70 MB,
 * for 8 MB of bytes). The buffers are joined in order; the first number
 * that is not a byte, in order, stops the program as bytes::from does,
 * its index counted over the whole. */
mim_val *mim_std_bytes_from_lists(mim_val *xss);
mim_val *mim_shrink_own(mim_val *xs, int64_t k, int32_t drop);

typedef struct {
    mim_val *xs, *f;
    mim_val **buf;   /* by the range's first element: its bytes */
    int64_t *end;    /* by the range's first element: one past its last */
    int64_t *bad;    /* by the range's first element: the bad number's place in its bytes, or -1 */
    int64_t *badv;   /* … and the number */
    int64_t base;
} bytes_each_ctx;

static void bytes_each_range(void *vc, int64_t lo, int64_t hi) {
    bytes_each_ctx *c = (bytes_each_ctx *)vc;
    lo += c->base;
    hi += c->base;
    /* written straight into the range's own list of bytes (room for 64 a
     * list to start with, doubled when that is not enough) */
    int64_t cap = 64 * (hi - lo) + 64, len = 0;
    mim_val *r = alloc(MIM_U8, 1, cap);
    int64_t bad = -1, badv = 0;
    mim_val *e = NULL;
    for (int64_t i = lo; i < hi && bad < 0; i++) {
        e = scalar_again(c->xs, i, e);
        mim_val *x = mim_call(c->f, 1, &e);
        if (!x || x->rank != 1 || IS_HANDLES(x) || IS_FLOAT(x->dtype)) mim_panic("bytes::from: expected a list of integers");
        int64_t n = x->len;
        if (len + n > cap) {
            while (len + n > cap) cap *= 2;
            mim_val *g = alloc(MIM_U8, 1, cap);
            if (len) memcpy(g->data, r->data, (size_t)len);
            mim_release(r);
            r = g;
        }
        uint8_t *out = (uint8_t *)r->data + len;
        if (x->dtype == MIM_U8) {
            if (n) memcpy(out, x->data, (size_t)n);
            len += n;
        } else {
            uint64_t any = 0;
            if (x->dtype == MIM_I64) {
                const int64_t *d = (const int64_t *)x->data;
                for (int64_t k = 0; k < n; k++) {
                    any |= (uint64_t)d[k];
                    out[k] = (uint8_t)d[k];
                }
            }
            if (x->dtype == MIM_I64 && !(any >> 8)) {
                len += n;
            } else {
                for (int64_t k = 0; k < n; k++) {
                    int64_t v = geti(x, k);
                    if (v < 0 || v > 255) {
                        bad = len + k;
                        badv = v;
                        break;
                    }
                    out[k] = (uint8_t)v;
                }
                if (bad < 0) len += n;
            }
        }
        mim_release(x);
    }
    if (e) mim_release(e);
    c->buf[lo] = mim_shrink_own(r, len, 0); /* (in place within its size class) */
    c->end[lo] = hi;
    c->bad[lo] = bad;
    c->badv[lo] = badv;
}

mim_val *mim_std_bytes_from_each(mim_val *xs, mim_val *f) {
    need(xs, "¨ (each)");
    if (xs->rank != 1 || f->dtype != MIM_FN || FN_DESC(f)->pure != 1) {
        mim_val *l = mim_each_fn(xs, f);
        mim_val *r = mim_std_bytes_from_lists(l);
        mim_release(l);
        return r;
    }
    int64_t n = xs->len;
    if (n == 0) return alloc(MIM_U8, 1, 0);
    mim_val **buf = (mim_val **)calloc((size_t)n, sizeof(mim_val *));
    int64_t *end = (int64_t *)malloc(sizeof(int64_t) * (size_t)n * 3);
    bytes_each_ctx c = {xs, f, buf, end, end + n, end + 2 * n, 0};
    if (n > 1 && g_nthreads > 1 && !t_in_parallel) {
        /* as mim_each_fn: the first elements timed, the rest shared out
         * once that is worth waking the threads */
        struct timespec a, b;
        clock_gettime(CLOCK_MONOTONIC, &a);
        int64_t done = 0, step = 1;
        while (done < n) {
            int64_t hi = done + step < n ? done + step : n;
            bytes_each_range(&c, done, hi);
            done = hi;
            if (done == n) break;
            clock_gettime(CLOCK_MONOTONIC, &b);
            int64_t spent = (int64_t)(b.tv_sec - a.tv_sec) * 1000000000 + (b.tv_nsec - a.tv_nsec);
            if (each_worth_sharing(spent, done, n - done)) {
                c.base = done;
                parallel_for_grain(n - done, fine_grain(n - done), bytes_each_range, &c);
                break;
            }
            step *= 2;
        }
    } else {
        bytes_each_range(&c, 0, n);
    }
    int64_t total = 0, ranges = 0;
    for (int64_t i = 0; i < n; i = end[i]) {
        ranges++;
        if (c.bad[i] >= 0) {
            int64_t at = total + c.bad[i], v = c.badv[i];
            for (int64_t j = 0; j < n; j = end[j]) mim_release(buf[j]);
            free(buf);
            free(end);
            char msg[128];
            snprintf(msg, sizeof msg, "bytes::from: %lld at index %lld is not a byte (0 … 255)", (long long)v, (long long)at);
            mim_panic(msg);
        }
        total += buf[i]->len;
    }
    if (ranges == 1) { /* one range (one core): its list is the result */
        mim_val *r = buf[0];
        free(buf);
        free(end);
        return r;
    }
    mim_val *r = alloc(MIM_U8, 1, total);
    int64_t at = 0;
    for (int64_t i = 0; i < n; i = end[i]) {
        int64_t k = buf[i]->len;
        if (k) memcpy((uint8_t *)r->data + at, buf[i]->data, (size_t)k);
        at += k;
        mim_release(buf[i]);
    }
    free(buf);
    free(end);
    return r;
}

/* ==== loop words: gather, trail, evolve, settle ========================== */

int64_t mim_truthy(mim_val *v);

static mim_val *call1(mim_val *f, mim_val *x) { return mim_call(f, 1, &x); }

static mim_val *call2(mim_val *f, mim_val *a, mim_val *b) {
    mim_val *args[2] = {a, b};
    return mim_call(f, 2, args);
}

static int fn_pure(const mim_val *f) { return f && f->dtype == MIM_FN && FN_DESC(f)->pure; }

/* Fold [lo, hi) of xs with f, left to right. */
static mim_val *fold_range(mim_val *xs, mim_val *f, int64_t lo, int64_t hi) {
    mim_val *acc = scalar_at(xs, lo);
    for (int64_t i = lo + 1; i < hi; i++) {
        mim_val *e = scalar_at(xs, i);
        mim_val *r = call2(f, acc, e);
        mim_release(acc);
        mim_release(e);
        acc = r;
    }
    return acc;
}

typedef struct {
    mim_val *xs, *f;
    int64_t n, chunk;
    mim_val **part;
} gather_ctx;

static void gather_chunks(void *vc, int64_t lo, int64_t hi) {
    gather_ctx *c = (gather_ctx *)vc;
    for (int64_t k = lo; k < hi; k++) {
        int64_t a = k * c->chunk, b = a + c->chunk < c->n ? a + c->chunk : c->n;
        c->part[k] = fold_range(c->xs, c->f, a, b);
    }
}

static int64_t loop_chunks(int64_t n) {
    int64_t k = (int64_t)g_nthreads * 4;
    return k < n ? k : n;
}

/* xs ▷ gather(f): combine every element with f. A pure f is applied as a
 * parallel tree (chunks fold on all cores, partial results combine in
 * order), which gives the same result as a left fold when f is associative. */
static mim_val *num_scan(mim_val *xs, mim_val *f, int scan, mim_val *into);

mim_val *mim_gather(mim_val *xs, mim_val *f) {
    need(xs, "gather");
    if (xs->rank >= 2) mim_panic("gather works on lists; for a matrix reduce its rows with +/ ×/ ⌈/ ⌊/, or reshape it with ⥊");
    if (xs->rank == 0) {
        mim_retain(xs);
        return xs;
    }
    int64_t n = xs->len;
    if (n == 0) mim_panic("gather of an empty array: there is no first value to start from");
    mim_val *fast = num_scan(xs, f, 0, NULL);
    if (fast) return fast;
    if (!fn_pure(f) || g_nthreads < 2 || n < 64) return fold_range(xs, f, 0, n);
    int64_t nch = loop_chunks(n);
    gather_ctx c = {xs, f, n, (n + nch - 1) / nch, NULL};
    nch = (n + c.chunk - 1) / c.chunk;
    c.part = (mim_val **)malloc(sizeof(mim_val *) * (size_t)nch);
    parallel_for_grain(nch, 1, gather_chunks, &c);
    mim_val *acc = c.part[0];
    for (int64_t k = 1; k < nch; k++) {
        mim_val *r = call2(f, acc, c.part[k]);
        mim_release(acc);
        mim_release(c.part[k]);
        acc = r;
    }
    free(c.part);
    return acc;
}

/* ---- trail and gather of + × max min over numbers: no boxing ----------------
 * A fixed chunk size (not the thread count) decides how the work is split,
 * so float results are the same on any number of threads. */

enum { SOP_NONE, SOP_ADD, SOP_MUL, SOP_MAX, SOP_MIN };

static int fast_op(const mim_val *f) {
    if (!f || f->dtype != MIM_FN || f->len != 0) return SOP_NONE; /* no captures */
    const char *n = FN_DESC(f)->name;
    if (!n) return SOP_NONE;
    if (!strcmp(n, "(Add)")) return SOP_ADD;
    if (!strcmp(n, "(Mul)")) return SOP_MUL;
    if (!strcmp(n, "(Max)")) return SOP_MAX;
    if (!strcmp(n, "(Min)")) return SOP_MIN;
    return SOP_NONE;
}

#define SCAN_CHUNK ((int64_t)1 << 16)

#define COMBINE(op, a, b) ((op) == SOP_ADD ? (a) + (b) : (op) == SOP_MUL ? (a) * (b) : (op) == SOP_MAX ? ((b) > (a) ? (b) : (a)) : ((b) < (a) ? (b) : (a)))

typedef struct {
    const void *src;
    void *dst; /* NULL: reduce only */
    int64_t n;
    int op, isf;
    void *last; /* per chunk: its own combined value */
    void *offset; /* per chunk: what all earlier chunks combine to */
} nscan_ctx;

static void nscan_local(void *vc, int64_t lo, int64_t hi) {
    nscan_ctx *c = (nscan_ctx *)vc;
    for (int64_t k = lo; k < hi; k++) {
        int64_t a = k * SCAN_CHUNK, b = a + SCAN_CHUNK < c->n ? a + SCAN_CHUNK : c->n;
        if (c->isf) {
            const double *x = (const double *)c->src;
            double *d = (double *)c->dst, acc = x[a];
            if (d) d[a] = acc;
            for (int64_t i = a + 1; i < b; i++) {
                acc = COMBINE(c->op, acc, x[i]);
                if (d) d[i] = acc;
            }
            ((double *)c->last)[k] = acc;
        } else {
            const int64_t *x = (const int64_t *)c->src;
            int64_t *d = (int64_t *)c->dst, acc = x[a];
            if (d) d[a] = acc;
            for (int64_t i = a + 1; i < b; i++) {
                /* wrapping, as Mimic's integer arithmetic */
                acc = c->op == SOP_ADD ? (int64_t)((uint64_t)acc + (uint64_t)x[i]) : c->op == SOP_MUL ? (int64_t)((uint64_t)acc * (uint64_t)x[i]) : COMBINE(c->op, acc, x[i]);
                if (d) d[i] = acc;
            }
            ((int64_t *)c->last)[k] = acc;
        }
    }
}

static void nscan_fix(void *vc, int64_t lo, int64_t hi) {
    nscan_ctx *c = (nscan_ctx *)vc;
    for (int64_t k = lo < 1 ? 1 : lo; k < hi; k++) {
        int64_t a = k * SCAN_CHUNK, b = a + SCAN_CHUNK < c->n ? a + SCAN_CHUNK : c->n;
        if (c->isf) {
            double off = ((double *)c->offset)[k], *d = (double *)c->dst;
            for (int64_t i = a; i < b; i++) d[i] = COMBINE(c->op, off, d[i]);
        } else {
            int64_t off = ((int64_t *)c->offset)[k], *d = (int64_t *)c->dst;
            for (int64_t i = a; i < b; i++)
                d[i] = c->op == SOP_ADD ? (int64_t)((uint64_t)off + (uint64_t)d[i]) : c->op == SOP_MUL ? (int64_t)((uint64_t)off * (uint64_t)d[i]) : COMBINE(c->op, off, d[i]);
        }
    }
}

/* trail (scan = 1) or gather (scan = 0) of a non-empty number vector with
 * a fast operator; NULL when this does not apply */
/* (into: the list the running results go to, xs itself when the caller
 * hands over a list held once (mim_trail_own); NULL, a new one) */
static mim_val *num_scan(mim_val *xs, mim_val *f, int scan, mim_val *into) {
    int op = fast_op(f);
    if (op == SOP_NONE || xs->rank != 1 || xs->len == 0 || (xs->dtype != MIM_I64 && xs->dtype != MIM_F64)) return NULL;
    int64_t n = xs->len, nch = (n + SCAN_CHUNK - 1) / SCAN_CHUNK;
    nscan_ctx c = {xs->data, NULL, n, op, xs->dtype == MIM_F64, malloc(8 * (size_t)nch), malloc(8 * (size_t)nch)};
    mim_val *r = NULL;
    if (scan) {
        r = into ? into : alloc(xs->dtype, 1, n);
        c.dst = r->data;
    }
    parallel_for_grain(nch, 1, nscan_local, &c);
    /* combine the chunks in order */
    if (c.isf) {
        double *last = (double *)c.last, *off = (double *)c.offset;
        for (int64_t k = 1; k < nch; k++) off[k] = k == 1 ? last[0] : COMBINE(op, off[k - 1], last[k - 1]);
        if (!scan) r = mim_float(nch == 1 ? last[0] : COMBINE(op, off[nch - 1], last[nch - 1]));
    } else {
        int64_t *last = (int64_t *)c.last, *off = (int64_t *)c.offset;
        for (int64_t k = 1; k < nch; k++)
            off[k] = k == 1 ? last[0]
                            : op == SOP_ADD ? (int64_t)((uint64_t)off[k - 1] + (uint64_t)last[k - 1])
                            : op == SOP_MUL ? (int64_t)((uint64_t)off[k - 1] * (uint64_t)last[k - 1])
                                           : COMBINE(op, off[k - 1], last[k - 1]);
        if (!scan) {
            int64_t t = nch == 1 ? last[0]
                                 : op == SOP_ADD ? (int64_t)((uint64_t)off[nch - 1] + (uint64_t)last[nch - 1])
                                 : op == SOP_MUL ? (int64_t)((uint64_t)off[nch - 1] * (uint64_t)last[nch - 1])
                                                : COMBINE(op, off[nch - 1], last[nch - 1]);
            r = mim_int(t);
        }
    }
    if (scan && nch > 1) parallel_for_grain(nch, 1, nscan_fix, &c);
    free(c.last);
    free(c.offset);
    return r;
}

typedef struct {
    mim_val *xs, *f;
    int64_t n, chunk;
    mim_val **out;
    mim_val **offset; /* per chunk: the combined value of all earlier chunks */
} trail_ctx;

static void trail_local(void *vc, int64_t lo, int64_t hi) {
    trail_ctx *c = (trail_ctx *)vc;
    for (int64_t k = lo; k < hi; k++) {
        int64_t a = k * c->chunk, b = a + c->chunk < c->n ? a + c->chunk : c->n;
        c->out[a] = scalar_at(c->xs, a);
        for (int64_t i = a + 1; i < b; i++) {
            mim_val *e = scalar_at(c->xs, i);
            c->out[i] = call2(c->f, c->out[i - 1], e);
            mim_release(e);
        }
    }
}

static void trail_fix(void *vc, int64_t lo, int64_t hi) {
    trail_ctx *c = (trail_ctx *)vc;
    for (int64_t k = lo; k < hi; k++) {
        if (k == 0) continue;
        int64_t a = k * c->chunk, b = a + c->chunk < c->n ? a + c->chunk : c->n;
        for (int64_t i = a; i < b; i++) {
            mim_val *r = call2(c->f, c->offset[k], c->out[i]);
            mim_release(c->out[i]);
            c->out[i] = r;
        }
    }
}

/* xs ▷ trail(f): every running result [x0, f(x0,x1), f(f(x0,x1),x2), …].
 * A pure f runs as a two-pass parallel prefix (f associative). */
mim_val *mim_trail(mim_val *xs, mim_val *f) {
    need(xs, "trail");
    if (xs->rank >= 2) mim_panic("trail works on lists; for a matrix reduce its rows with +/ ×/ ⌈/ ⌊/, or reshape it with ⥊");
    if (xs->rank == 0) {
        mim_retain(xs);
        return xs;
    }
    int64_t n = xs->len;
    if (n == 0) return alloc(xs->dtype == MIM_F64 ? MIM_F64 : MIM_I64, 1, 0);
    mim_val *fast = num_scan(xs, f, 1, NULL);
    if (fast) return fast;
    trail_ctx c = {xs, f, n, n, NULL, NULL};
    c.out = (mim_val **)malloc(sizeof(mim_val *) * (size_t)n);
    if (!fn_pure(f) || g_nthreads < 2 || n < 64) {
        trail_local(&c, 0, 1);
    } else {
        int64_t nch = loop_chunks(n);
        c.chunk = (n + nch - 1) / nch;
        nch = (n + c.chunk - 1) / c.chunk;
        parallel_for_grain(nch, 1, trail_local, &c);
        /* offsets: what all earlier chunks combine to (sequential, nch values) */
        c.offset = (mim_val **)calloc((size_t)nch, sizeof(mim_val *));
        for (int64_t k = 1; k < nch; k++) {
            mim_val *last = c.out[k * c.chunk - 1];
            if (k == 1) {
                mim_retain(last);
                c.offset[1] = last;
            } else {
                c.offset[k] = call2(f, c.offset[k - 1], last);
            }
        }
        parallel_for_grain(nch, 1, trail_fix, &c);
        for (int64_t k = 1; k < nch; k++) mim_release(c.offset[k]);
        free(c.offset);
    }
    mim_val *r = mim_array_lit(n, c.out);
    for (int64_t i = 0; i < n; i++) mim_release(c.out[i]);
    free(c.out);
    return r;
}

/* xs ▷ trail(f), xs handed over: the running results written over xs when
 * nothing else holds it and f is + × max or min of numbers (each element is
 * read before its result is written); else mim_trail's, xs released. */
mim_val *mim_trail_own(mim_val *xs, mim_val *f) {
    if (xs && xs->rank == 1 && xs->len > 0 && (xs->dtype == MIM_I64 || xs->dtype == MIM_F64) && fast_op(f) != SOP_NONE
        && __atomic_load_n(&xs->rc, __ATOMIC_ACQUIRE) == 1)
        return num_scan(xs, f, 1, xs);
    mim_val *r = mim_trail(xs, f);
    mim_release(xs);
    return r;
}

/* x ▷ evolve(n, step): apply step n times. */
mim_val *mim_evolve(mim_val *x, int64_t n, mim_val *step) {
    if (n < 0) mim_panic("evolve: the number of steps cannot be negative");
    mim_retain(x);
    mim_loop_open();
    for (int64_t i = 0; i < n; i++) {
        mim_val *nx = call1(step, x);
        mim_release(x);
        x = nx;
    }
    mim_loop_close();
    return x;
}

/* x ▷ settle(step, done): apply step until done(x) holds (checked first). */
mim_val *mim_settle(mim_val *x, mim_val *step, mim_val *done) {
    mim_retain(x);
    mim_loop_open();
    for (;;) {
        mim_val *d = call1(done, x);
        int64_t stop = mim_truthy(d);
        mim_release(d);
        if (stop) {
            mim_loop_close();
            return x;
        }
        mim_val *nx = call1(step, x);
        mim_release(x);
        x = nx;
    }
}

/* ==== indexing =========================================================== */

static int64_t check_index(mim_val *xs, mim_val *i) {
    need(xs, "index");
    need(i, "index");
    if (xs->rank == 0) mim_panic("cannot index a scalar");
    if (i->rank != 0 || IS_FLOAT(i->dtype)) mim_panic("index must be an integer scalar");
    int64_t k = geti(i, 0);
    if (k < 0 || k >= xs->len) {
        char buf[128];
        snprintf(buf, sizeof buf, "index %lld out of bounds for length %lld", (long long)k, (long long)xs->len);
        mim_panic(buf);
    }
    return k;
}

static mim_val *map_get(mim_val *m, mim_val *k);
static void map_set(mim_val **slot, mim_val *k, mim_val *v);

/* an unshared copy with the same shape */
static mim_val *copy_whole(mim_val *a) {
    mim_val *r = alloc_like(a->dtype, a);
    memcpy(r->data, a->data, (size_t)a->len * elsize(a->dtype));
    if (mim_prof_on) {
        __atomic_fetch_add(&mim_prof_copy_bytes, (int64_t)a->len * elsize(a->dtype), __ATOMIC_RELAXED);
        __atomic_fetch_add(&mim_prof_copies, 1, __ATOMIC_RELAXED);
    }
    retain_children(r);
    return r;
}

/* a scalar index into the leading axis */
static int64_t check_index_dim(mim_val *xs, mim_val *i) {
    need(i, "index");
    if (i->rank != 0 || IS_FLOAT(i->dtype) || IS_HANDLES(i)) mim_panic("index must be an integer scalar");
    int64_t k = geti(i, 0), d = dim_of(xs, 0);
    if (k < 0 || k >= d) {
        char buf[128];
        snprintf(buf, sizeof buf, "index %lld out of bounds for %lld rows", (long long)k, (long long)d);
        mim_panic(buf);
    }
    return k;
}

/* `m[i, j, …]`: the index is a tuple. Returns how many indices it holds and
 * the flat offset of the cell they select (`*cell` elements long). */
static int is_tuple(const mim_val *v) {
    return v && v->dtype == MIM_OBJ && v->rank == 0 && v->desc && v->desc->variant && v->desc->variant[0] == 0 &&
           strcmp(v->desc->type_name, "tuple") == 0;
}

static int64_t multi_offset(mim_val *xs, mim_val *t, int *nidx, int64_t *cell) {
    need(xs, "index");
    int n = (int)t->len;
    if (xs->rank == 0) mim_panic("cannot index a scalar");
    if (n > xs->rank) {
        char buf[128];
        snprintf(buf, sizeof buf, "%d indices for an array with %d dimension(s)", n, xs->rank);
        mim_panic(buf);
    }
    mim_val **h = (mim_val **)t->data;
    int64_t off = 0, stride = xs->len;
    for (int k = 0; k < n; k++) {
        mim_val *ik = h[k];
        if (ik->rank != 0 || IS_FLOAT(ik->dtype) || IS_HANDLES(ik)) mim_panic("index must be an integer scalar");
        int64_t d = dim_of(xs, k), v = geti(ik, 0);
        if (v < 0 || v >= d) {
            char buf[160];
            snprintf(buf, sizeof buf, "index %lld out of bounds for dimension %d of length %lld", (long long)v, k, (long long)d);
            mim_panic(buf);
        }
        stride /= d ? d : 1;
        off += v * stride;
    }
    *nidx = n;
    *cell = stride;
    return off;
}

/* compiled `xs[i]` on a vector of numbers that is not in bounds (or not
 * such a vector): the error, as mim_index would give it; never returns */
/* `(xs ⌿ mask)[k]` found no k-th kept element: the message indexing the
 * filtered list would give */
/* compiled `m[i, j]` of an array of rank 2 or more: index i of dimension k
 * (of length d) out of bounds, the message the runtime's indexing gives */
void mim_dim_fail(int64_t i, int64_t k, int64_t d, const char *at) {
    if (at) t_fail_at = at;
    char buf[160];
    snprintf(buf, sizeof buf, "index %lld out of bounds for dimension %d of length %lld", (long long)i, (int)k, (long long)d);
    mim_panic(buf);
}

void mim_bounds_fail(int64_t i, int64_t len, const char *at) {
    if (at) t_fail_at = at;
    char buf[128];
    snprintf(buf, sizeof buf, "index %lld out of bounds for length %lld", (long long)i, (long long)len);
    mim_panic(buf);
}

void mim_index_fail(mim_val *xs, int64_t i, const char *at) {
    if (at) t_fail_at = at;
    need(xs, "index");
    if (xs->rank == 1 && (i < 0 || i >= xs->len)) {
        char buf[128];
        snprintf(buf, sizeof buf, "index %lld out of bounds for length %lld", (long long)i, (long long)xs->len);
        mim_panic(buf);
    }
    char buf[160];
    snprintf(buf, sizeof buf, "index: expected a list of numbers, found %s", dtname(xs));
    mim_panic(buf);
}

/* A list stored with element type `dtype` (I64, F64 or BOOL): a value's
 * type says how it is stored, so a list of integers written where floats
 * are expected becomes floats here, once, not at every read. Returns a new
 * reference; `v` stays the caller's. Anything that cannot be converted is
 * returned as it is, for the usual error at its use. */
static const char *dt_word(int dt) {
    switch (dt) {
    case MIM_I8: return "an i8";
    case MIM_I16: return "an i16";
    case MIM_I32: return "an i32";
    case MIM_U8: return "a u8";
    case MIM_U16: return "a u16";
    case MIM_U32: return "a u32";
    case MIM_U64: return "a u64";
    default: return "an i64";
    }
}

/* Element k of the list (or scalar) v as a value of the integer dtype dt
 * (i64, u8, i32 or a sized one): the same number, or the program stops (a
 * value the type cannot hold, a fraction): a narrowing conversion at a
 * typed place. */
static int64_t int_as(int dt, const mim_val *v, int64_t k) {
    char buf[128];
    if (IS_FLOAT(v->dtype)) {
        double x = getf(v, k);
        int ok = x == floor(x) && (dt == MIM_U64 ? x >= 0 && x < 18446744073709551616.0 : x >= -9223372036854775808.0 && x < 9223372036854775808.0);
        int64_t i = ok ? f2i_dt(dt, x) : 0;
        if (ok && (dt == MIM_U64 || fits_dt(dt, i))) return i;
        snprintf(buf, sizeof buf, "%s cannot hold %.17g", dt_word(dt), x);
        mim_panic(buf);
    }
    int64_t x = geti(v, k);
    int big = v->dtype == MIM_U64 && x < 0; /* a u64 of 2^63 or more */
    /* (an i64 and a u64 convert into each other by their bit pattern, as in C) */
    if (dt == MIM_U64 || dt == MIM_I64 || (!big && fits_dt(dt, x))) return x;
    if (big) snprintf(buf, sizeof buf, "%s cannot hold %llu", dt_word(dt), (unsigned long long)(uint64_t)x);
    else snprintf(buf, sizeof buf, "%s cannot hold %lld", dt_word(dt), (long long)x);
    mim_panic(buf);
    return 0;
}

/* A list handed to a parameter declared another kind (`[i64]` to `b:
 * [u8]`) is converted at the call. Called again and again with the same
 * list (a step function of a `settle` given the document), that was a copy
 * of the whole list each call: quadratic (`utf8` with a `[u8]` parameter
 * 0.55 G instructions to 170 G). The last few conversions of each thread
 * are kept, each holding its source: a list held twice is never changed in
 * place, so the same source is the same numbers, and the copy is handed out
 * again. Cleared when a worker finishes its part of a job and at exit, so
 * nothing outlives the work that made it; a list held only by its caller
 * and an entry is let go when it is about to change in place (own_plain),
 * so `b = push(b, x)` after handing `b` still grows it in place. */
#define CONV_MEMO 4
#define CONV_MEMO_MIN 32 /* (shorter lists: converting is as cheap) */
typedef struct { mim_val *src, *conv; int32_t dtype; } conv_memo_t;
static __thread conv_memo_t t_conv_memo[CONV_MEMO];
static __thread int t_conv_next;

/* ==== records stored flat (MIM_RECS) ==== */

/* the handles among a record's n fields retained (bit i of `raw`: field i a
 * number) */
static void recs_retain(int64_t *f, int64_t n, uint64_t raw) {
    for (int64_t k = 0; k < n; k++)
        if (!(k < 64 && (raw >> k) & 1) && f[k]) mim_retain((mim_val *)f[k]);
}

/* A list of n records of descriptor d stored flat, its fields not set. */
mim_val *mim_recs_new(const mim_desc *d, int64_t n) {
    mim_val *v = alloc(MIM_RECS, 1, n * d->nfields);
    v->desc = d;
    return v;
}

/* Record r (handed over) stored as element i of the flat records at base
 * (nf fields each): its fields moved there, r's block let go (when held
 * elsewhere too: its handles retained, r released). */
void mim_recs_put(int64_t *base, int64_t i, int64_t nf, mim_val *r) {
    int64_t *d = base + i * nf;
    fields_copy(d, (const int64_t *)r->data, nf);
    if (__atomic_load_n(&r->rc, __ATOMIC_ACQUIRE) == 1) {
        free_block(&t_heap, r);
    } else {
        recs_retain(d, nf, r->desc ? r->desc->raw : 0);
        mim_release(r);
    }
}

/* A record of descriptor d, its fields not set (a loop's over flat records
 * sets them before each use). */
mim_val *mim_recs_record(const mim_desc *d) {
    mim_val *r = alloc(MIM_OBJ, 0, d->nfields);
    r->desc = d;
    return r;
}

/* A record's block (held once, its handles given away) let go. */
void mim_recs_free_shell(mim_val *r) { free_block(&t_heap, r); }

/* Each thread's record lent to a loop's function for each element of a flat
 * list (its fields copied in, not retained), by descriptor. */
#define RECS_SCRATCH 8
static __thread mim_val *t_recs_scratch[RECS_SCRATCH];
static __thread mim_val **t_recs_retired;
static __thread int64_t t_recs_retired_n, t_recs_retired_cap;

mim_val *mim_recs_scratch(const mim_desc *d) {
    for (int k = 0; k < RECS_SCRATCH; k++)
        if (t_recs_scratch[k] && t_recs_scratch[k]->desc == d) return t_recs_scratch[k];
    mim_val *s = alloc(MIM_OBJ, 0, d->nfields);
    s->desc = d;
    memset(s->data, 0, (size_t)d->nfields * sizeof(int64_t));
    for (int k = 0; k < RECS_SCRATCH; k++)
        if (!t_recs_scratch[k]) {
            t_recs_scratch[k] = s;
            return s;
        }
    /* (all taken: the oldest one set aside, still lent where a loop runs,
     * and let go with the rest) */
    if (t_recs_retired_n == t_recs_retired_cap) {
        int64_t cap = t_recs_retired_cap ? 2 * t_recs_retired_cap : 8;
        mim_val **nr = (mim_val **)realloc(t_recs_retired, sizeof(mim_val *) * (size_t)cap);
        if (!nr) mim_panic("out of memory");
        t_recs_retired = nr;
        t_recs_retired_cap = cap;
    }
    t_recs_retired[t_recs_retired_n++] = t_recs_scratch[0];
    t_recs_scratch[0] = s;
    return s;
}

/* A lent record the function kept (its count above 1): its handles
 * retained, so it is a record of its own now, and the thread's reference
 * let go; a new one to lend from now on. */
mim_val *mim_recs_kept(mim_val *s) {
    const mim_desc *d = s->desc;
    for (int k = 0; k < RECS_SCRATCH; k++)
        if (t_recs_scratch[k] == s) t_recs_scratch[k] = NULL;
    for (int64_t k = 0; k < t_recs_retired_n; k++)
        if (t_recs_retired[k] == s) t_recs_retired[k--] = t_recs_retired[--t_recs_retired_n];
    recs_retain((int64_t *)s->data, s->len, d ? d->raw : 0);
    mim_release(s);
    return mim_recs_scratch(d);
}

/* The record to lend for the next element: s itself while only the
 * thread holds it, a new one when the function kept it (or none yet). */
mim_val *mim_recs_lend(mim_val *s, const mim_desc *d) {
    return s ? mim_recs_kept(s) : mim_recs_scratch(d);
}

/* the thread's lent records let go (its part of a job done, or it ends) */
static void recs_scratch_drop(mim_val *s) {
    if (__atomic_load_n(&s->rc, __ATOMIC_ACQUIRE) != 1) recs_retain((int64_t *)s->data, s->len, s->desc ? s->desc->raw : 0);
    else memset(s->data, 0, (size_t)s->len * sizeof(int64_t));
    mim_release(s);
}

static void recs_scratch_clear(void) {
    for (int k = 0; k < RECS_SCRATCH; k++) {
        mim_val *s = t_recs_scratch[k];
        if (!s) continue;
        t_recs_scratch[k] = NULL;
        recs_scratch_drop(s);
    }
    for (int64_t k = 0; k < t_recs_retired_n; k++) recs_scratch_drop(t_recs_retired[k]);
    t_recs_retired_n = 0;
}

/* The flat records v (lent) as a list of records, each made from its
 * fields (handles retained): for any use other than a fused loop's. */
mim_val *mim_recs_box(mim_val *v) {
    const mim_desc *d = v->desc;
    int64_t nf = d->nfields, n = nf ? v->len / nf : 0;
    mim_val *out = alloc(MIM_BOXED, 1, n);
    for (int64_t i = 0; i < n; i++) {
        mim_val *r = alloc(MIM_OBJ, 0, nf);
        r->desc = d;
        memcpy(r->data, (int64_t *)v->data + i * nf, (size_t)nf * sizeof(int64_t));
        recs_retain((int64_t *)r->data, nf, d->raw);
        ((mim_val **)out->data)[i] = r;
    }
    return out;
}

static void recs_scratch_clear(void);
static void conv_memo_clear(void) {
    recs_scratch_clear();
    for (int k = 0; k < CONV_MEMO; k++) {
        if (t_conv_memo[k].src) {
            mim_val *a = t_conv_memo[k].src, *b = t_conv_memo[k].conv;
            t_conv_memo[k].src = t_conv_memo[k].conv = NULL;
            mim_release(b);
            mim_release(a);
        }
    }
}

/* xs held by an entry: the entry let go (its copy released), 1; else 0 */
static int conv_memo_drop(const mim_val *xs) {
    if (xs->len < CONV_MEMO_MIN) return 0;
    for (int k = 0; k < CONV_MEMO; k++) {
        if (t_conv_memo[k].src == xs) {
            mim_val *a = t_conv_memo[k].src, *b = t_conv_memo[k].conv;
            t_conv_memo[k].src = t_conv_memo[k].conv = NULL;
            mim_release(b);
            mim_release(a);
            return 1;
        }
    }
    return 0;
}

mim_val *mim_vec_as(mim_val *v, int32_t dtype);
mim_val *mim_vec_as_memo(mim_val *v, int32_t dtype) {
    if (!v || v->rank < 1 || v->len < CONV_MEMO_MIN) return mim_vec_as(v, dtype);
    for (int k = 0; k < CONV_MEMO; k++) {
        if (t_conv_memo[k].src == v && t_conv_memo[k].dtype == dtype) {
            mim_retain(t_conv_memo[k].conv);
            return t_conv_memo[k].conv;
        }
    }
    mim_val *r = mim_vec_as(v, dtype); /* (stops the program on a number that does not fit, as before) */
    if (r == v || !r) return r;
    conv_memo_t *e = &t_conv_memo[t_conv_next];
    t_conv_next = (t_conv_next + 1) % CONV_MEMO;
    if (e->src) {
        mim_val *a = e->src, *b = e->conv;
        e->src = e->conv = NULL;
        mim_release(b);
        mim_release(a);
    }
    mim_retain(v);
    mim_retain(r);
    e->src = v;
    e->conv = r;
    e->dtype = dtype;
    return r;
}

static mim_val *cplx_vec_as(mim_val *v, int32_t dtype);
mim_val *mim_vec_as(mim_val *v, int32_t dtype) {
    if (IS_CPLX(dtype) && v && v->rank >= 1 && v->dtype != dtype) return cplx_vec_as(v, dtype);
    /* f32 and sized integer lists (and bytes): from any list of numbers
     * (rounded to f32; an integer type stops the program on a value it
     * cannot hold, or a fraction); a list of integers as i64 (a u64 of
     * 2^63 or more stops it) */
    int to_int = IS_SIZED(dtype) || dtype == MIM_U8 || (dtype == MIM_I64 && v && (IS_SIZED(v->dtype) || v->dtype == MIM_U8));
    if (v && v->rank >= 1 && (dtype == MIM_F32 || to_int) && v->dtype != dtype && !IS_HANDLES(v) && v->dtype != MIM_CHAR && !IS_CPLX(v->dtype)) {
        int64_t n = v->len;
        mim_val *r = alloc(dtype, v->rank, n);
        if (v->rank >= 2) set_shape(r, v->rank, SHAPE(v));
        /* i64s to bytes (the compiler's lists proven bytes, a declared
         * `[u8]`): every value checked at once (their bits or'd: none
         * above 255, none negative), then narrowed, both loops vectorised;
         * a value that does not fit goes the element-by-element way below,
         * which stops the program naming it */
        if (dtype == MIM_U8 && v->dtype == MIM_I64) {
            const int64_t *x = (const int64_t *)v->data;
            uint64_t all = 0;
            for (int64_t k = 0; k < n; k++) all |= (uint64_t)x[k];
            if (all <= 255) {
                uint8_t *o = (uint8_t *)r->data;
                for (int64_t k = 0; k < n; k++) o[k] = (uint8_t)x[k];
                return r;
            }
        }
        for (int64_t k = 0; k < n; k++) {
            if (dtype == MIM_F32) ((float *)r->data)[k] = (float)getf(v, k);
            else if (v->dtype == MIM_BOOL || (!IS_FLOAT(v->dtype) && holds_dt(dtype, v->dtype))) seti(r, k, geti(v, k));
            else seti(r, k, int_as(dtype, v, k)); /* (stops on a value that does not fit: r is not freed, the program ends) */
        }
        return r;
    }
    /* a list of boxed numbers (a `flatten`, a list grown from `[]` the
     * generic way): the typed list its declaration asks for, when every
     * element is a number of that kind (an empty list included) */
    if (v && v->rank == 1 && v->dtype == MIM_BOXED && (dtype == MIM_I64 || dtype == MIM_F64)) {
        mim_val **xs = (mim_val **)v->data;
        int64_t n = v->len;
        int ok = 1;
        for (int64_t k = 0; k < n && ok; k++) {
            mim_val *x = xs[k];
            ok = x && x->rank == 0 && (x->dtype == MIM_I64 || x->dtype == MIM_BOOL || x->dtype == MIM_I32 || (dtype == MIM_F64 && (x->dtype == MIM_F64 || x->dtype == MIM_F32)));
        }
        if (ok) {
            mim_val *r = alloc(dtype, 1, n);
            for (int64_t k = 0; k < n; k++) {
                if (dtype == MIM_F64) ((double *)r->data)[k] = getf(xs[k], 0);
                else ((int64_t *)r->data)[k] = geti(xs[k], 0);
            }
            return r;
        }
    }
    /* a list of truth values: an empty list of numbers (`[]`), or a list
     * of boxed truth values, made one; anything else as it is */
    if (v && dtype == MIM_BOOL && v->rank == 1 && v->dtype != MIM_BOOL) {
        int ok = v->len == 0 ? IS_NUMDT(v->dtype) || v->dtype == MIM_BOXED : v->dtype == MIM_BOXED;
        mim_val **xs = (mim_val **)v->data;
        for (int64_t k = 0; ok && k < v->len; k++) ok = xs[k] && xs[k]->rank == 0 && xs[k]->dtype == MIM_BOOL;
        if (ok) {
            mim_val *r = alloc(MIM_BOOL, 1, v->len);
            for (int64_t k = 0; k < v->len; k++) ((uint8_t *)r->data)[k] = ((uint8_t *)xs[k]->data)[0] != 0;
            return r;
        }
        mim_retain(v);
        return v;
    }
    if (!v || v->dtype == dtype || v->rank == 0 || (v->dtype != MIM_I64 && v->dtype != MIM_BOOL && !IS_SIZED(v->dtype) && v->dtype != MIM_U8 && v->dtype != MIM_F32)) {
        mim_retain(v);
        return v;
    }
    if (dtype != MIM_F64 && !(dtype == MIM_I64 && v->dtype == MIM_BOOL)) {
        mim_retain(v);
        return v;
    }
    int64_t n = v->len;
    mim_val *r = alloc(dtype, v->rank, n);
    if (v->rank >= 2) set_shape(r, v->rank, SHAPE(v));
    for (int64_t k = 0; k < n; k++) {
        if (dtype == MIM_F64) ((double *)r->data)[k] = getf(v, k);
        else ((int64_t *)r->data)[k] = geti(v, k);
    }
    return r;
}

/* A list bound where a list of numbers of `dtype` is declared, `depth`
 * lists deep (`[u8]`: 1, `[[u8]]`: 2), from a value of another or unknown
 * kind (`let rs: [[u8]] = rows(3)` of an `[[i64]]`, an untyped function's
 * result): each list converted as mim_vec_as converts it, row by row, and
 * checked to be such a list, or the program stops here, at the binding. A
 * value that passes is what the reads of a typed list rely on. Returns a
 * new reference; `v` stays the caller's. */
static mim_val *matrix_rows(const mim_val *m);
mim_val *mim_list_as(mim_val *v, int32_t dtype, int32_t depth, const char *what) {
    if (depth <= 1) {
        mim_val *r = mim_vec_as(v, dtype);
        if (!r || r->rank != 1 || r->dtype != dtype) {
            char buf[256];
            const char *want = dtype == MIM_U8 ? "[u8]" : dtype == MIM_F64 ? "[f64]" : dtype == MIM_BOOL ? "[bool]" : dtype == MIM_I64 ? "[i64]" : "a list of numbers";
            snprintf(buf, sizeof buf, "%s: expected %s, found %s", what ? what : "value", want, r ? dtname(r) : "()");
            mim_panic(buf);
        }
        return r;
    }
    mim_val *src = v;
    int own = 0;
    /* (a matrix of numbers: as a list of its rows) */
    if (v && v->rank == 2 && IS_NUMDT(v->dtype)) {
        src = matrix_rows(v);
        own = 1;
    }
    /* (an empty list of numbers, `[]`: no rows) */
    if (src && src->rank == 1 && src->len == 0 && IS_NUMDT(src->dtype)) {
        if (!own) mim_retain(src);
        return src;
    }
    if (!src || src->rank != 1 || src->dtype != MIM_BOXED) {
        char buf[256];
        snprintf(buf, sizeof buf, "%s: expected a list of lists, found %s", what ? what : "value", src ? dtname(src) : "()");
        mim_panic(buf);
    }
    int64_t n = src->len;
    mim_val **rows = (mim_val **)src->data;
    mim_val *out = NULL;
    for (int64_t k = 0; k < n; k++) {
        mim_val *r = mim_list_as(rows[k], dtype, depth - 1, what);
        if (r != rows[k] && !out) {
            out = alloc(MIM_BOXED, 1, n);
            for (int64_t j = 0; j < k; j++) {
                mim_retain(rows[j]);
                ((mim_val **)out->data)[j] = rows[j];
            }
        }
        if (out) ((mim_val **)out->data)[k] = r;
        else mim_release(r);
    }
    if (!out) {
        if (!own) mim_retain(src);
        return src;
    }
    if (own) mim_release(src);
    return out;
}

/* A scalar as f32 or i32 (a `let x: f32 = …` or an f32 field): rounded to
 * f32; i32 stops the program on a value it cannot hold. */
static mim_val *cplx_scalar_as(mim_val *v, int32_t dtype);
mim_val *mim_scalar_as(mim_val *v, int32_t dtype) {
    need(v, "a number");
    if (v->rank != 0 || IS_HANDLES(v) || v->dtype == MIM_CHAR) {
        char buf[128];
        snprintf(buf, sizeof buf, "expected a number, found %s", dtname(v));
        mim_panic(buf);
    }
    if (v->dtype == dtype) {
        mim_retain(v);
        return v;
    }
    if (IS_CPLX(dtype)) return cplx_scalar_as(v, dtype);
    if (IS_CPLX(v->dtype)) mim_panic("a complex number where a real number is expected: take its part, `math::re(z)`, or its magnitude, `math::abs(z)`");
    if (dtype == MIM_F32) return mim_float32(getf(v, 0));
    if (dtype == MIM_F64) return mim_float(getf(v, 0));
    return mim_intk(dtype, int_as(dtype, v, 0));
}

/* A vector of `n` elements stored as `dtype`, for a list the compiler keeps
 * in registers (codegen as_fixed): a new reference, converted from integers
 * or truth values when needed; anything else stops the program. */
mim_val *mim_fixed_in(mim_val *v, int32_t dtype, int64_t n, const char *what) {
    if (v && v->rank == 1 && v->len == n && v->dtype == dtype) {
        mim_retain(v);
        return v;
    }
    mim_val *r = mim_vec_as(v, dtype);
    if (r && r->rank == 1 && r->len == n && r->dtype == dtype) return r;
    char buf[200];
    snprintf(buf, sizeof buf, "%s: expected a list of %lld %s, found %s", what, (long long)n,
             dtype == MIM_F64 ? "floats" : dtype == MIM_BOOL ? "truth values" : "integers", r ? dtname(r) : "nothing");
    mim_panic(buf);
    return NULL;
}

mim_val *mim_index(mim_val *xs, mim_val *i) {
    MEMCHECK(xs, "read");
    MEMCHECK(i, "read");
    if (xs && xs->dtype == MIM_MAP) return map_get(xs, i);
    if (is_tuple(i)) {
        int n;
        int64_t cell, off = multi_offset(xs, i, &n, &cell);
        if (n == xs->rank) return scalar_at(xs, off);
        /* fewer indices than dimensions: the sub-array they select */
        mim_val *r = alloc_shaped(xs->dtype, xs->rank - n, SHAPE(xs) + n);
        size_t es = elsize(xs->dtype);
        memcpy(r->data, (char *)xs->data + (size_t)off * es, (size_t)cell * es);
        retain_children(r);
        return r;
    }
    if (xs && xs->rank >= 2) {
        int64_t k = check_index_dim(xs, i);
        return cell_at(xs, k);
    }
    return scalar_at(xs, check_index(xs, i));
}

/* ==== pattern matching helpers ========================================== */

/* Is `o` a record built from descriptor `d`? */
/* A record of the type `d` describes, read field by field into registers
 * by compiled code (codegen as_flat); anything else stops the program. */
void mim_check_record(mim_val *o, const mim_desc *d, const char *what) {
    if (o && o->dtype == MIM_OBJ && o->rank == 0 && o->desc == d) return;
    char buf[200];
    snprintf(buf, sizeof buf, "%s: expected a %s record, found %s", what, d && d->type_name ? d->type_name : "", o ? dtname(o) : "nothing");
    mim_panic(buf);
}

int64_t mim_pat_is(mim_val *o, const mim_desc *d) { return o && o->dtype == MIM_OBJ && o->rank == 0 && o->desc == d; }

/* Length of a vector (an array or string), or -1 for anything else. */
int64_t mim_pat_len(mim_val *v) {
    if (!v || v->rank != 1 || v->dtype == MIM_MAP) return -1;
    return v->len;
}

/* Element `i` of a vector already known to be long enough (owned). */
mim_val *mim_pat_at(mim_val *v, int64_t i) { return scalar_at(v, i); }

/* The elements from `start` on (owned). */
mim_val *mim_pat_rest(mim_val *v, int64_t start) { return slice(v, start, v->len - start); }

void mim_set_cell(mim_val **slot, int64_t off, int64_t cell, mim_val *v); /* mimic_own.c */

/* Copy-on-write element store: mutates in place when uniquely owned. */
static void set_flat(mim_val **slot, int64_t k, mim_val *v);

void mim_set_index(mim_val **slot, mim_val *i, mim_val *v) {
    if (*slot && (*slot)->dtype == MIM_MAP) {
        map_set(slot, i, v);
        return;
    }
    mim_val *xs = *slot;
    int64_t k;
    if (is_tuple(i)) {
        int n;
        int64_t cell;
        k = multi_offset(xs, i, &n, &cell);
        /* fewer indices than dimensions: a whole row (or cell) */
        if (n != xs->rank) {
            mim_set_cell(slot, k, cell, v);
            return;
        }
    } else {
        if (xs && xs->rank >= 2) { /* m[i] = row */
            if (i->rank != 0 || IS_FLOAT(i->dtype) || IS_HANDLES(i)) mim_panic("index must be an integer scalar");
            int64_t d = dim_of(xs, 0), r = geti(i, 0);
            if (r < 0 || r >= d) {
                char buf[160];
                snprintf(buf, sizeof buf, "index %lld out of bounds for dimension 0 of length %lld", (long long)r, (long long)d);
                mim_panic(buf);
            }
            int64_t cell = d ? xs->len / d : 0;
            mim_set_cell(slot, r * cell, cell, v);
            return;
        }
        k = check_index(xs, i);
    }
    set_flat(slot, k, v);
}

/* xs[i] = v on a list of handles (records, texts, lists), compiled by the
 * Mimic IR: xs owned, changed in place when held once (else a copy, its
 * handles retained), v owned and stored as it is; the list out */
mim_val *mim_put_handle_own(mim_val *xs, int64_t i, mim_val *v) {
    if (xs->rank != 1 || i < 0 || i >= xs->len) mim_index_fail(xs, i, NULL);
    if (__atomic_load_n(&xs->rc, __ATOMIC_ACQUIRE) > 1) {
        mim_val *c = copy_whole(xs);
        mim_release(xs);
        xs = c;
    }
    mim_val **h = (mim_val **)xs->data;
    mim_release(h[i]);
    h[i] = v;
    return xs;
}

/* xs[k] = v for a flat position already checked (copy-on-write) */
static void cplx_set_flat(mim_val **slot, int64_t k, mim_val *v);
static void set_flat(mim_val **slot, int64_t k, mim_val *v) {
    mim_val *xs = *slot;
    need(v, "indexed assignment");
    if (xs->dtype == MIM_BOXED) { /* a list of handles: replace one (copy-on-write) */
        if (__atomic_load_n(&xs->rc, __ATOMIC_ACQUIRE) > 1) {
            mim_val *c = copy_whole(xs);
            mim_release(xs);
            *slot = xs = c;
        }
        mim_val **h = (mim_val **)xs->data;
        mim_retain(v);
        mim_release(h[k]);
        h[k] = v;
        return;
    }
    if (v->rank != 0 || IS_HANDLES(v)) mim_panic("indexed assignment: a numeric array can only hold scalars");
    if (xs->dtype == MIM_U8) { /* bytes stay bytes: 0 … 255 */
        if (v->dtype == MIM_F64 || geti(v, 0) < 0 || geti(v, 0) > 255) mim_panic("indexed assignment: a byte is an integer from 0 to 255");
        if (__atomic_load_n(&xs->rc, __ATOMIC_ACQUIRE) > 1) {
            mim_val *c = copy_whole(xs);
            mim_release(xs);
            *slot = xs = c;
        }
        ((uint8_t *)xs->data)[k] = (uint8_t)geti(v, 0);
        return;
    }
    int newdt = xs->dtype;
    if (__builtin_expect(IS_CPLX(v->dtype) || IS_CPLX(xs->dtype), 0)) { /* complex: the list becomes complex if it was not */
        cplx_set_flat(slot, k, v);
        return;
    }
    if (IS_FLOAT(v->dtype) && !IS_FLOAT(xs->dtype)) newdt = MIM_F64;
    if (newdt == xs->dtype && __atomic_load_n(&xs->rc, __ATOMIC_ACQUIRE) > 1) {
        /* shared, same kind of number: one copy of the bytes */
        mim_val *c = copy_whole(xs);
        mim_release(xs);
        *slot = xs = c;
    } else if (newdt != xs->dtype) {
        mim_val *c = alloc_like(newdt, xs);
        for (int64_t j = 0; j < xs->len; j++) {
            if (IS_FLOAT(newdt)) setf(c, j, getf(xs, j));
            else seti(c, j, geti(xs, j));
        }
        mim_release(xs);
        *slot = xs = c;
    }
    if (IS_FLOAT(xs->dtype)) setf(xs, k, getf(v, 0));
    else seti(xs, k, geti(v, 0));
}

/* xs[i0][i1]…[i(n-1)] = v on a variable's value (`g[r][c] = v`): the value
 * owned in, the value out. Each level is copied only where it is shared and
 * written in place otherwise: a list of lists has its element taken out,
 * changed and put back (so the row is not shared with the list while it
 * changes); an array of n or more dimensions has the element (or the cell)
 * written at its offset. */
mim_val *mim_set_in_v(mim_val *xs, int64_t n, mim_val **idx, mim_val *v) {
    MEMCHECK(xs, "write");
    if (n == 1) {
        mim_val *slot = xs;
        mim_set_index(&slot, idx[0], v);
        return slot;
    }
    need(xs, "indexed assignment");
    if (xs->dtype == MIM_BOXED && xs->rank == 1) {
        int64_t k = check_index(xs, idx[0]);
        if (__atomic_load_n(&xs->rc, __ATOMIC_ACQUIRE) > 1) {
            mim_val *c = copy_whole(xs);
            mim_release(xs);
            xs = c;
        }
        mim_val **h = (mim_val **)xs->data;
        /* the list's reference to the element passes to the inner write and
         * comes back as its result */
        h[k] = mim_set_in_v(h[k], n - 1, idx + 1, v);
        return xs;
    }
    if (xs->rank >= n && !IS_HANDLES(xs) && xs->dtype != MIM_MAP) {
        int64_t off = 0;
        for (int64_t j = 0; j < n; j++) {
            mim_val *i = idx[j];
            need(i, "index");
            if (i->rank != 0 || IS_FLOAT(i->dtype) || IS_HANDLES(i)) mim_panic("index must be an integer scalar");
            int64_t d = dim_of(xs, (int)j), r = geti(i, 0);
            if (r < 0 || r >= d) {
                char buf[160];
                snprintf(buf, sizeof buf, "index %lld out of bounds for dimension %lld of length %lld", (long long)r, (long long)j, (long long)d);
                mim_panic(buf);
            }
            off = off * d + r;
        }
        int64_t cell = 1;
        for (int j = (int)n; j < xs->rank; j++) cell *= dim_of(xs, j);
        mim_val *slot = xs;
        if (n == xs->rank) set_flat(&slot, off, v);
        else mim_set_cell(&slot, off * cell, cell, v);
        return slot;
    }
    /* anything else (a map, a list of mixed values): the element read, written
     * and stored back, copy-on-write */
    mim_val *inner = mim_index(xs, idx[0]);
    inner = mim_set_in_v(inner, n - 1, idx + 1, v);
    mim_val *slot = xs;
    mim_set_index(&slot, idx[0], inner);
    mim_release(inner);
    return slot;
}

int64_t mim_par_grain(void) { return g_grain; }
/* the worker count (MIMIC_THREADS, else the CPUs online): compiled code
 * picks a sequential or a parallel way of doing something with it */
int64_t mim_thread_count(void) { return g_nthreads; }

/* Length of a vector a fused kernel reads directly (its element type must be
 * exactly the one the compiler inferred; an empty one has none to read, so
 * `⍳ 0 ¨ f` made as integers serves where floats are expected). */
int64_t mim_vec_len(mim_val *v, int32_t dtype) {
    need(v, "array operand");
    if (v->rank != 1 || (v->dtype != dtype && v->len != 0)) {
        char buf[160];
        snprintf(buf, sizeof buf, "internal error: fused kernel expected a vector of dtype %d, found %s", dtype, dtname(v));
        mim_panic(buf);
    }
    return v->len;
}

/* `a or b` / `a and b` with a value whose type is known only when it runs:
 * whether a alone decides (a single truth value: true for `or`, false for
 * `and`), so b need not run; lists go element by element (mim_binop) */
int64_t mim_decides(mim_val *a, int64_t is_or) {
    if (!a || IS_HANDLES(a) || a->rank != 0) return 0;
    int t = getf(a, 0) != 0;
    return is_or ? t : !t;
}

int64_t mim_truthy(mim_val *v) {
    need(v, "condition");
    if (IS_HANDLES(v)) mim_panic("condition must be a number or bool, found a record or list");
    if (v->rank != 0) mim_panic("condition must be a scalar, found an array (reduce it first, e.g. with ⌈/)");
    return getf(v, 0) != 0;
}

static int type_ok(mim_val *v, int32_t ty);

/* Non-panicking test, used by compiled dispatch thunks. */
int32_t mim_is_type(mim_val *v, int32_t ty) { return type_ok(v, ty); }

void mim_check_type(mim_val *v, int32_t ty, const char *what) {
    MEMCHECK(v, "read");
    if (type_ok(v, ty)) return;
    static const char *names[] = {"", "integer scalar", "f64 scalar", "bool", "char", "str", "[i64]", "[f64]", "[bool]", "function", "[u8]", "f32 scalar", "i32 scalar", "[f32]", "[i32]", "complex number", "list of complex numbers"};
    char buf[256];
    snprintf(buf, sizeof buf, "type error: %s expected %s, found %s", what, names[ty], dtname(v));
    mim_panic(buf);
}

/* A value given where an array of rank 2 or more is declared (`want`, as
 * written: `[f64 × _ × 3]`): of rank `rank`, its elements of kind `dt`
 * (MIM_I64, MIM_F64 or MIM_BOOL: integers given for floats were converted
 * by the compiled code first; `loose`: before that conversion, so they are
 * taken here and a wrong rank named with what the value held), and each dimension
 * `dims[k]` that is known (> 0) the same; else the program stops. */
void mim_check_shape(mim_val *v, int32_t dt, int32_t rank, const int64_t *dims, const char *want, const char *what, int32_t loose) {
    MEMCHECK(v, "read");
    int ok = v && v->rank == rank && rank >= 2
        && (v->dtype == dt || (loose && ((dt == MIM_F64 && (v->dtype == MIM_I64 || v->dtype == MIM_BOOL)) || (dt == MIM_I64 && v->dtype == MIM_BOOL))));
    for (int k = 0; ok && k < rank; k++)
        if (dims[k] > 0 && SHAPE(v)[k] != dims[k]) ok = 0;
    if (ok) return;
    char got[160];
    if (v && v->rank >= 2 && v->dtype != MIM_MAP) {
        const char *el = v->dtype == MIM_F64 ? "f64" : v->dtype == MIM_I64 ? "i64" : v->dtype == MIM_BOOL ? "bool" : dtname(v);
        int n = snprintf(got, sizeof got, "[%s", el);
        for (int k = 0; k < v->rank && n < (int)sizeof got - 24; k++) n += snprintf(got + n, sizeof got - (size_t)n, " × %lld", (long long)SHAPE(v)[k]);
        snprintf(got + n, sizeof got - (size_t)n, "]");
    } else {
        snprintf(got, sizeof got, "%s", v ? dtname(v) : "nothing");
    }
    char buf[400];
    snprintf(buf, sizeof buf, "type error: %s expected %s, found %s", what, want, got);
    mim_panic(buf);
}

static int type_ok(mim_val *v, int32_t ty) {
    int ok = 0;
    if (v) {
        int s = v->rank == 0;
        switch (ty) {
        case TY_INT: ok = s && (v->dtype == MIM_I64 || v->dtype == MIM_BOOL || IS_INTDT(v->dtype)); break;
        case TY_FLOAT: ok = s && (v->dtype == MIM_F64 || v->dtype == MIM_I64 || v->dtype == MIM_BOOL || v->dtype == MIM_F32 || IS_INTDT(v->dtype)); break;
        case TY_BOOL: ok = s && v->dtype == MIM_BOOL; break;
        case TY_CHAR: ok = s && v->dtype == MIM_CHAR; break;
        case TY_STR: ok = !s && v->dtype == MIM_CHAR; break;
        case TY_INTVEC: ok = !s && (v->dtype == MIM_I64 || v->dtype == MIM_BOOL); break;
        case TY_FLOATVEC: ok = !s && (v->dtype == MIM_F64 || v->dtype == MIM_I64 || v->dtype == MIM_BOOL); break;
        case TY_BOOLVEC: ok = !s && v->dtype == MIM_BOOL; break;
        case TY_FN: ok = v->dtype == MIM_FN; break;
        case TY_BYTES: ok = !s && v->dtype == MIM_U8; break;
        case TY_F32: ok = s && v->dtype == MIM_F32; break;
        case TY_I32: ok = s && v->dtype == MIM_I32; break;
        case TY_F32VEC: ok = !s && v->dtype == MIM_F32; break;
        case TY_I32VEC: ok = !s && v->dtype == MIM_I32; break;
        case TY_COMPLEX: ok = s && (IS_CPLX(v->dtype) || IS_NUMDT(v->dtype)); break;
        case TY_COMPLEXVEC: ok = !s && (IS_CPLX(v->dtype) || IS_NUMDT(v->dtype)); break;
        /* the sized integers: a value or a list of that dtype (TY_SIZED + dtype, TY_SIZEDVEC + dtype) */
        default:
            if (ty >= TY_SIZED && ty < TY_SIZED + 32) ok = s && v->dtype == ty - TY_SIZED;
            else if (ty >= TY_SIZEDVEC && ty < TY_SIZEDVEC + 32) ok = !s && v->dtype == ty - TY_SIZEDVEC;
            break;
        }
    }
    return ok;
}

/* ==== FFI marshalling ==================================================== */

int64_t mim_as_i64(mim_val *v) {
    need(v, "FFI argument");
    if (v->rank != 0) mim_panic("FFI: expected a scalar argument");
    return geti(v, 0);
}

double mim_as_f64(mim_val *v) {
    need(v, "FFI argument");
    if (v->rank != 0) mim_panic("FFI: expected a scalar argument");
    if (IS_CPLX(v->dtype)) mim_panic("a complex number where a real number is expected: take its part, `math::re(z)`, or its magnitude, `math::abs(z)`");
    return getf(v, 0);
}

const char *mim_cstr(mim_val *v) {
    need(v, "FFI argument");
    if (v->dtype != MIM_CHAR || v->rank != 1) mim_panic("FFI: cstr parameter expects a string");
    return (const char *)v->data;
}

void *mim_dataptr(mim_val *v) {
    need(v, "FFI argument");
    return v->data;
}

/* The interaction-net layer lives in its own file but is compiled as part of
 * this translation unit so it can use the allocator and kernels directly. */
#ifndef MIMIC_NO_NET
#include "mimic_net.c"
#endif
/* standard-library intrinsics (strings, lists, maps) */
#include "mimic_std.c"
/* the event loop: coroutines for tasks that wait */
#include "mimic_sched.c"
/* program basics: arguments, environment, files, directories, paths */
#include "mimic_io.c"
/* the browser side of ui::run */
#include "mimic_ui.c"
/* networking: TCP, HTTP client and server */
#include "mimic_socket.c"
/* the json module */
#include "mimic_json.c"
/* native windows for ui (macOS) */
#include "mimic_window.c"
/* GPU kernels (Metal, macOS) */
#include "mimic_gpu.c"
/* lists and maps handed over by compiled code, changed in place (last, so
 * the code of everything above stays where it is) */
#include "mimic_own.c"
/* complex numbers (0.4.6): last, for the same reason */
#include "mimic_cplx.c"
/* compress::deflate and inflate (0.4.7): the same */
#include "mimic_deflate.c"

/* (last in the runtime, so that adding them moves no other function:
 * programs that never call them keep their code where it was) */
/* `if has(m, k) { … m[k] … }`: the index of k's entry, or -1; the branch
 * then reads the value once (mim_map_word_at) */
int64_t mim_map_entry_i(mim_val *m, int64_t k) { return map_find_i(map_check(m, "has"), k, NULL); }
int64_t mim_map_entry_f(mim_val *m, double k) { return map_find_f(map_check(m, "has"), k, NULL); }
int64_t mim_map_entry_s(mim_val *m, mim_val *k) { return map_find_s(map_check(m, "has"), k, NULL, NULL); }

/* entry e's value as a word of kind vk */
uint64_t mim_map_word_at(mim_val *m, int64_t e, int64_t vk) { return val_word_as(m, e, (int)vk); }

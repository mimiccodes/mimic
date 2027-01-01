/* Mimic runtime — array layer (Milestone 1).
 *
 * Every Mimic value is a refcounted, immutable-by-default array handle.
 * Scalars are rank-0 arrays. Compiled code follows one ownership rule:
 *   - runtime functions BORROW their arguments and return an OWNED (+1) value;
 *   - compiled Mimic functions borrow parameters and return an owned value.
 * The compiler inserts mim_retain/mim_release, so there is no GC and no
 * use-after-free. `mut` writes are copy-on-write (in place when rc == 1).
 *
 * Refcounts are atomic and bulk kernels run on a thread pool
 * (MIMIC_THREADS, MIMIC_PAR_GRAIN). The interaction-net layer holds ARR
 * handles as opaque nodes: DUP = retain, ERA = release.
 */
#ifndef MIMIC_RT_H
#define MIMIC_RT_H
#include <stdint.h>

/* BOXED: vector of handles (nested arrays, lists of strings/records).
 * OBJ: record or union variant — `len` field handles plus a descriptor. */
typedef enum { MIM_I64 = 0, MIM_F64 = 1, MIM_BOOL = 2, MIM_CHAR = 3, MIM_BOXED = 4, MIM_OBJ = 5, MIM_FN = 6, MIM_MAP = 7, MIM_U8 = 8, MIM_F32 = 9, MIM_I32 = 10, MIM_C128 = 11, MIM_C64 = 12, MIM_I8 = 13, MIM_I16 = 14, MIM_U16 = 15, MIM_U32 = 16, MIM_U64 = 17 } mim_dtype;

typedef struct {
    const char *type_name;
    const char *variant;      /* NULL for records */
    int32_t tag;              /* variant index */
    int32_t nfields;
    const char *const *fields; /* record field names */
    uint64_t raw, fbits, bbits; /* fields stored as raw numbers (bit i: field i): i64, f64, bool;
                                 * both fbits and bbits: a u64 (the other sized whole numbers
                                 * are raw i64s) */
} mim_desc;
#ifndef MIM_SLOT_U64
#define MIM_SLOT_U64(d, i) (((((d)->fbits & (d)->bbits) >> (i)) & 1) != 0)
#endif

/* FN: a function value. `len` captured handles (its environment) plus a
 * descriptor; `code(env, args)` borrows both and returns an owned value. */
typedef struct mim_val mim_val;
typedef mim_val *(*mim_code)(mim_val *const *env, mim_val *const *args);
typedef struct {
    const char *name;
    mim_code code;
    int32_t arity;
    int32_t pure; /* no side effects: `¨` may run it in parallel */
} mim_fn_desc;

typedef struct mim_val {
    int64_t rc;
    int32_t dtype;
    int32_t rank;   /* 0 = scalar, 1 = vector (higher ranks: M4) */
    int64_t len;    /* element count */
    const mim_desc *desc; /* MIM_OBJ only */
    _Alignas(8) unsigned char data[]; /* the elements: header and elements are one allocation */
} mim_val;

typedef mim_val *(*mim_fn1)(mim_val *);

/* lifecycle */
void mim_rt_init(int32_t argc, char **argv);
/* start the runtime if nothing has yet (C programs calling exported Mimic) */
void mim_rt_ensure(void);
/* a malloc'd copy of a Mimic string, for C callers to free() */
char *mim_cstr_dup(mim_val *v);
int32_t mim_rt_shutdown(int32_t leak_check);
void mim_retain(mim_val *v);
void mim_release(mim_val *v);
void mim_panic(const char *msg);
void mim_at_fail(const char *at);
void mim_panic_at(const char *msg, const char *at) __attribute__((noreturn));

/* constructors */
mim_val *mim_int(int64_t x);
mim_val *mim_float(double x);
/* complex numbers: two f64 (c128) or two f32 (c64) */
mim_val *mim_complex(double re, double im);
mim_val *mim_complex64(double re, double im);
mim_val *mim_bool(int64_t x);
mim_val *mim_str(const char *s, int64_t len);
mim_val *mim_array_lit(int64_t n, mim_val **elems);
/* literals: created once (immortal) and cached in *slot */
mim_val *mim_lit_int(mim_val **slot, int64_t x);
mim_val *mim_lit_float(mim_val **slot, double x);
mim_val *mim_lit_str(mim_val **slot, const char *s, int64_t len);
mim_val *mim_lit_list(mim_val **slot, mim_val *v);

/* operators: opcodes match mimic_syntax::ast::{BinOp, UnOp} */
mim_val *mim_binop(int32_t op, mim_val *a, mim_val *b);
mim_val *mim_unop(int32_t op, mim_val *a);
/* primitives: opcodes match mimic_syntax::glyphs::Prim */
mim_val *mim_prim1(int32_t prim, mim_val *a);
int64_t mim_reduce_i64(int32_t prim, mim_val *a);
int64_t mim_count_u8_table(const uint8_t *b, int64_t n, const uint8_t *tab);
mim_val *mim_prim2(int32_t prim, mim_val *a, mim_val *b);
mim_val *mim_matmul_t(mim_val *a, mim_val *b, int32_t t);
/* pure != 0: f has no side effects, so elements may be processed in parallel */
mim_val *mim_each(mim_val *xs, mim_fn1 f, int32_t pure);
mim_val *mim_index(mim_val *xs, mim_val *i);
void mim_index_fail(mim_val *xs, int64_t i, const char *at) __attribute__((noreturn));
void mim_bounds_fail(int64_t i, int64_t len, const char *at) __attribute__((noreturn));
void mim_byte_fail(int64_t v, int64_t i, const char *at) __attribute__((noreturn));
void mim_width_fail(int64_t v, const char *type, const char *at) __attribute__((noreturn));
void mim_sort_i64_small(int64_t *a, int64_t n);
void mim_sort_f64_small(double *a, int64_t n);
void mim_set_index(mim_val **slot, mim_val *i, mim_val *v);
mim_val *mim_set_in_v(mim_val *xs, int64_t n, mim_val **idx, mim_val *v);
int64_t mim_truthy(mim_val *v);
void mim_check_type(mim_val *v, int32_t ty, const char *what);
void mim_dim_fail(int64_t i, int64_t k, int64_t d, const char *at);
void mim_check_shape(mim_val *v, int32_t dt, int32_t rank, const int64_t *dims, const char *want, const char *what, int32_t loose);

/* strings, records, variants */
mim_val *mim_format(mim_val *v);
mim_val *mim_concat(int64_t n, mim_val **parts);
int64_t mim_str_eq(mim_val *a, mim_val *b);
mim_val *mim_obj(const mim_desc *d, int64_t n, mim_val **fields);
mim_val *mim_closure(const mim_fn_desc *d, int64_t nenv, mim_val **env);
mim_val *mim_closure_checked(const mim_fn_desc *pure, const mim_fn_desc *effects, int64_t nenv, mim_val **env);
mim_val *mim_call(mim_val *f, int32_t argc, mim_val **args);
mim_val *mim_each_fn(mim_val *xs, mim_val *f);
int64_t mim_obj_tag(mim_val *o);
mim_val *mim_obj_get(mim_val *o, int64_t i);
mim_val *mim_obj_take(mim_val *o, int64_t i);
mim_val *mim_obj_get_named(mim_val *o, const char *name);
mim_val *mim_obj_with(mim_val *o, int64_t i, mim_val *v);
int64_t mim_unwrap_ok(mim_val *v);
int64_t mim_route(mim_val *str, int64_t n, const int64_t *kinds, const char *const *texts, mim_val **out);
int64_t mim_route_spans(mim_val *str, int64_t n, const int64_t *kinds, const char *const *texts, int64_t *spans);
mim_val *mim_route_text(mim_val *str, const int64_t *spans, int64_t k);
int64_t mim_route_int(mim_val *str, const int64_t *spans, int64_t k);
double mim_route_float(mim_val *str, const int64_t *spans, int64_t k);

/* FFI marshalling */
int64_t mim_as_i64(mim_val *v);
double mim_as_f64(mim_val *v);
const char *mim_cstr(mim_val *v);
void *mim_dataptr(mim_val *v);
mim_val *mim_from_cstr(const char *s);

#endif

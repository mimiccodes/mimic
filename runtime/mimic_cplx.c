/* Complex numbers (0.4.6): their arithmetic, printing, conversions and
 * the math module's functions on them. Last in the runtime (#included at
 * the end of mimic_rt.c), so that they move no other function: the hot
 * paths keep one rarely taken branch each, to a function here. */

/* element i as a complex number (a real number: its imaginary part 0) */
static void getc2(const mim_val *v, int64_t i, double *re, double *im) {
    if (v->dtype == MIM_C128) {
        *re = ((const double *)v->data)[2 * i];
        *im = ((const double *)v->data)[2 * i + 1];
    } else if (v->dtype == MIM_C64) {
        *re = (double)((const float *)v->data)[2 * i];
        *im = (double)((const float *)v->data)[2 * i + 1];
    } else {
        *re = getf(v, i);
        *im = 0.0;
    }
}

static void setc2(mim_val *v, int64_t i, double re, double im) {
    if (v->dtype == MIM_C128) {
        ((double *)v->data)[2 * i] = re;
        ((double *)v->data)[2 * i + 1] = im;
    } else {
        ((float *)v->data)[2 * i] = (float)re;
        ((float *)v->data)[2 * i + 1] = (float)im;
    }
}

/* a complex number: `3j4` is mim_complex(3, 4) */
mim_val *mim_complex(double re, double im) {
    mim_val *v = alloc(MIM_C128, 0, 1);
    ((double *)v->data)[0] = re;
    ((double *)v->data)[1] = im;
    return v;
}

mim_val *mim_complex64(double re, double im) {
    mim_val *v = alloc(MIM_C64, 0, 1);
    ((float *)v->data)[0] = (float)re;
    ((float *)v->data)[1] = (float)im;
    return v;
}

/* the element type of arithmetic with a complex number on either side:
 * complex beats every real number; c64 next to c128 or f64 as f32 next
 * to f64 (types.rs num_join) */
static int cplx_dtype(int a, int ra, int b, int rb) {
    int wa = a == MIM_C128 || a == MIM_F64, wb = b == MIM_C128 || b == MIM_F64;
    if (a == MIM_C64 && b == MIM_C64) return MIM_C64;
    if (a == MIM_C64 && !wb) return MIM_C64;
    if (b == MIM_C64 && !wa) return MIM_C64;
    if (a == MIM_C64 && (ra == 0) != (rb == 0)) return ra ? MIM_C64 : MIM_C128;
    if (b == MIM_C64 && (ra == 0) != (rb == 0)) return rb ? MIM_C64 : MIM_C128;
    return MIM_C128;

}

/* `a / b` on complex numbers (Smith's method: no overflow on the way) */
static void cplx_div(double a, double b, double c, double d, double *re, double *im) {
    if (fabs(c) >= fabs(d)) {
        if (c == 0.0 && d == 0.0) {
            *re = a / c;
            *im = b / c;
            return;
        }
        double r = d / c, t = 1.0 / (c + d * r);
        *re = (a + b * r) * t;
        *im = (b - a * r) * t;
    } else {
        double r = c / d, t = 1.0 / (c * r + d);
        *re = (a * r + b) * t;
        *im = (b * r - a) * t;
    }
}

typedef struct { int op; const mim_val *a, *b; mim_val *r; int64_t sa, sb; } cbin_ctx;

static void cplx_binop_range(void *vc, int64_t lo, int64_t hi) {
    cbin_ctx *c = (cbin_ctx *)vc;
    for (int64_t i = lo; i < hi; i++) {
        double a, b, x, y, re = 0, im = 0;
        getc2(c->a, i * c->sa, &a, &b);
        getc2(c->b, i * c->sb, &x, &y);
        switch (c->op) {
        case OP_ADD: re = a + x; im = b + y; break;
        case OP_SUB: re = a - x; im = b - y; break;
        case OP_MUL: re = a * x - b * y; im = a * y + b * x; break;
        case OP_DIV: cplx_div(a, b, x, y, &re, &im); break;
        case OP_EQ: seti(c->r, i, a == x && b == y); continue;
        case OP_NE: seti(c->r, i, !(a == x && b == y)); continue;
        }
        setc2(c->r, i, re, im);
    }
}

/* arithmetic and equality with a complex number on either side */
static mim_val *cplx_binop(int op, mim_val *a, mim_val *b) {
    if (op != OP_ADD && op != OP_SUB && op != OP_MUL && op != OP_DIV && op != OP_EQ && op != OP_NE)
        mim_panic("complex numbers take + - × ÷, == and ≠ (they have no order)");
    if (a->dtype == MIM_CHAR || b->dtype == MIM_CHAR) mim_panic("arithmetic on text and a complex number");
    const mim_val *like = a->rank ? a : b->rank ? b : NULL;
    if (a->rank && b->rank && !same_shape(a, b)) {
        char buf[200];
        snprintf(buf, sizeof buf, "length mismatch: %lld vs %lld", (long long)a->len, (long long)b->len);
        mim_panic(buf);
    }
    int dt = op == OP_EQ || op == OP_NE ? MIM_BOOL : arith_dtype(a->dtype, a->rank, b->dtype, b->rank);
    mim_val *r = like ? alloc_like(dt, like) : alloc(dt, 0, 1);
    cbin_ctx c = {op, a, b, r, a->rank ? 1 : 0, b->rank ? 1 : 0};
    parallel_for(like ? like->len : 1, cplx_binop_range, &c);
    if (!like && dt == MIM_BOOL) {
        int64_t x = geti(r, 0);
        mim_release(r);
        return mim_bool(x);
    }
    return r;
}

/* -z (and ∣ z, the magnitude, an f64) */
static mim_val *cplx_unop(int op, mim_val *a) {
    if (op != UOP_NEG && op != UOP_ABS) mim_panic("complex numbers take - (negation) and ∣ (magnitude)");
    mim_val *r = alloc_like(op == UOP_ABS ? MIM_F64 : a->dtype, a);
    for (int64_t i = 0; i < a->len; i++) {
        double re, im;
        getc2(a, i, &re, &im);
        if (op == UOP_ABS) ((double *)r->data)[i] = hypot(re, im);
        else setc2(r, i, -re, -im);
    }
    return r;
}

/* one part of a complex number as its literal writes it: the shortest
 * digits that read back the same, `¯` for a negative part, no `.0` */
static void fmt_cpart(sbuf *b, double x, int f32) {
    char buf[64];
    if (f32 && isfinite(x)) {
        for (int prec = 6; prec <= 9; prec++) {
            snprintf(buf, sizeof buf, "%.*g", prec, x);
            if (strtof(buf, NULL) == (float)x) break;
        }
    } else {
        fmt_f64(buf, sizeof buf, x);
    }
    if (x == 0.0) { /* (−0 too: `4j¯0` would read as a sign that is not there) */
        sb_str(b, "0");
    } else if (buf[0] == '-') {
        sb_str(b, "¯");
        sb_str(b, buf + 1);
    } else {
        sb_str(b, buf);
    }
}

static void fmt_cplx(sbuf *b, const mim_val *v, int64_t i) {
    double re, im;
    getc2(v, i, &re, &im);
    fmt_cpart(b, re, v->dtype == MIM_C64);
    sb_str(b, "j");
    fmt_cpart(b, im, v->dtype == MIM_C64);
}

static mim_val *cplx_at(const mim_val *xs, int64_t i) {
    double re, im;
    getc2(xs, i, &re, &im);
    return xs->dtype == MIM_C128 ? mim_complex(re, im) : mim_complex64(re, im);
}

/* +/ and ×/ of complex numbers, in order */
static mim_val *cplx_reduce(int prim, mim_val *a) {
    if (prim != P_SUM && prim != P_PRODUCT) mim_panic("complex numbers have no order: no maximum or minimum");
    if (a->rank >= 2) mim_panic("+/ and ×/ of complex numbers take a list");
    double re = prim == P_SUM ? 0.0 : 1.0, im = 0.0;
    for (int64_t i = 0; i < a->len; i++) {
        double x, y;
        getc2(a, i, &x, &y);
        if (prim == P_SUM) {
            re += x;
            im += y;
        } else {
            double t = re * x - im * y;
            im = re * y + im * x;
            re = t;
        }
    }
    return a->dtype == MIM_C128 ? mim_complex(re, im) : mim_complex64(re, im);
}

static mim_val *cplx_matmul(const mim_val *a, const mim_val *b, int64_t n, int64_t k, int64_t m) {
    int64_t dims[2];
    int R = 0;
    if (a->rank == 2) dims[R++] = n;
    if (b->rank == 2) dims[R++] = m;
    int dt = arith_dtype(a->dtype, 1, b->dtype, 1);
    mim_val *r = R == 0 ? alloc(dt, 0, 1) : alloc_shaped(dt, R, dims);
    for (int64_t i = 0; i < n; i++)
        for (int64_t j = 0; j < m; j++) {
            double re = 0, im = 0;
            for (int64_t t = 0; t < k; t++) {
                double p, q, x, y;
                getc2(a, i * k + t, &p, &q);
                getc2(b, t * m + j, &x, &y);
                re += p * x - q * y;
                im += p * y + q * x;
            }
            setc2(r, i * m + j, re, im);
        }
    return r;
}

/* lists of complex numbers: from any list of numbers (or of boxed ones) */
static mim_val *cplx_vec_as(mim_val *v, int32_t dtype) {
    if (v->dtype == MIM_CHAR || v->dtype == MIM_OBJ || v->dtype == MIM_MAP || v->dtype == MIM_FN) {
        mim_retain(v);
        return v;
    }
    int64_t n = v->len;
    mim_val **xs = v->dtype == MIM_BOXED ? (mim_val **)v->data : NULL;
    for (int64_t k = 0; xs && k < n; k++)
        if (!xs[k] || xs[k]->rank != 0 || !(IS_NUMDT(xs[k]->dtype) || IS_CPLX(xs[k]->dtype))) {
            mim_retain(v);
            return v;
        }
    mim_val *r = alloc(dtype, v->rank, n);
    if (v->rank >= 2) set_shape(r, v->rank, SHAPE(v));
    for (int64_t k = 0; k < n; k++) {
        double re, im;
        if (xs) getc2(xs[k], 0, &re, &im);
        else getc2(v, k, &re, &im);
        setc2(r, k, re, im);
    }
    return r;
}

static mim_val *cplx_scalar_as(mim_val *v, int32_t dtype) {
    double re, im;
    getc2(v, 0, &re, &im);
    return dtype == MIM_C128 ? mim_complex(re, im) : mim_complex64(re, im);
}

static void cplx_set_flat(mim_val **slot, int64_t k, mim_val *v) {
    mim_val *xs = *slot;
    if (!IS_CPLX(xs->dtype)) {
        mim_val *c = alloc_like(v->dtype, xs);
        for (int64_t j = 0; j < xs->len; j++) setc2(c, j, getf(xs, j), 0.0);
        mim_release(xs);
        *slot = xs = c;
    } else if (__atomic_load_n(&xs->rc, __ATOMIC_ACQUIRE) > 1) {
        mim_val *c = copy_whole(xs);
        mim_release(xs);
        *slot = xs = c;
    }
    double re, im;
    getc2(v, 0, &re, &im);
    setc2(xs, k, re, im);
}

/* the parts of a number on the heap, for compiled code that keeps a
 * complex number in registers (a real number: its imaginary part 0) */
static void cplx_need(const mim_val *v) {
    need(v, "complex number");
    if (v->rank != 0 || !(IS_CPLX(v->dtype) || IS_NUMDT(v->dtype))) {
        char buf[128];
        snprintf(buf, sizeof buf, "type error: expected a complex number, found %s", dtname(v));
        mim_panic(buf);
    }
}

double mim_cplx_re(mim_val *v) {
    double re, im;
    cplx_need(v);
    getc2(v, 0, &re, &im);
    return re;
}

double mim_cplx_im(mim_val *v) {
    double re, im;
    cplx_need(v);
    getc2(v, 0, &re, &im);
    return im;
}

static int64_t cplx_equal(const mim_val *a, const mim_val *b) {
    for (int64_t i = 0; i < a->len; i++) {
        double p, q, x, y;
        getc2(a, i, &p, &q);
        getc2(b, i, &x, &y);
        if (p != x || q != y) return 0;
    }
    return 1;
}

static int cplx_has_nan(const mim_val *v) {
    for (int64_t i = 0; i < v->len; i++) {
        double p, q;
        getc2(v, i, &p, &q);
        if (p != p || q != q) return 1;
    }
    return 0;
}

/* ==== complex numbers (0.4.6) ============================================
 * `3j4` is __complex(3, 4); math::re, im, conj, abs, arg, exp and sqrt of
 * a complex number (the compiler computes them in registers where it knows
 * the type: these are for values whose type it does not) */

mim_val *mim_std___complex(mim_val *re, mim_val *im) { return mim_complex(math_arg(re, "complex"), math_arg(im, "complex")); }
mim_val *mim_std_math_complex(mim_val *re, mim_val *im) { return mim_complex(math_arg(re, "complex"), math_arg(im, "complex")); }

/* a number's two parts (a real number: its imaginary part 0) */
static void cplx_arg(mim_val *z, const char *fn, double *re, double *im) {
    if (!z || z->rank != 0 || !(IS_CPLX(z->dtype) || (IS_NUMDT(z->dtype) && z->dtype != MIM_BOOL))) {
        char buf[96];
        snprintf(buf, sizeof buf, "math::%s: expected a number", fn);
        mim_panic(buf);
    }
    getc2(z, 0, re, im);
}

static mim_val *cplx_like(const mim_val *z, double re, double im) { return z->dtype == MIM_C64 ? mim_complex64(re, im) : mim_complex(re, im); }

mim_val *mim_std_math_re(mim_val *z) { double re, im; cplx_arg(z, "re", &re, &im); return mim_float(re); }
mim_val *mim_std_math_im(mim_val *z) { double re, im; cplx_arg(z, "im", &re, &im); return mim_float(im); }
mim_val *mim_std_math_arg(mim_val *z) { double re, im; cplx_arg(z, "arg", &re, &im); return mim_float(atan2(im, re)); }
mim_val *mim_std_math_conj(mim_val *z) {
    double re, im;
    cplx_arg(z, "conj", &re, &im);
    if (!IS_CPLX(z->dtype)) { mim_retain(z); return z; }
    return cplx_like(z, re, -im);
}
mim_val *mim_std_math_abs(mim_val *z) {
    double re, im;
    cplx_arg(z, "abs", &re, &im);
    if (IS_CPLX(z->dtype)) return mim_float(hypot(re, im));
    if (IS_FLOAT(z->dtype)) return z->dtype == MIM_F32 ? mim_float32(fabs(re)) : mim_float(fabs(re));
    int64_t x = geti(z, 0);
    if (x < 0 && !dt_unsigned(z->dtype)) x = -x;
    return IS_SIZED(z->dtype) ? mim_intk(z->dtype, x) : mim_int(x);
}

/* eᶻ and the principal square root (the one with a real part ≥ 0) */
void mim_cplx_exp(double re, double im, double *r, double *i) {
    double m = exp(re);
    *r = im == 0.0 ? m : m * cos(im);
    *i = im == 0.0 ? im : m * sin(im);
}

void mim_cplx_sqrt(double re, double im, double *r, double *i) {
    if (re == 0.0 && im == 0.0) {
        *r = 0.0;
        *i = im;
        return;
    }
    double t = sqrt((fabs(re) + hypot(re, im)) / 2.0);
    if (re >= 0.0) {
        *r = t;
        *i = im / (2.0 * t);
    } else {
        *r = fabs(im) / (2.0 * t);
        *i = copysign(t, im);
    }
}

mim_val *mim_std_math_cexp(mim_val *z) {
    double re, im, r, i;
    cplx_arg(z, "exp", &re, &im);
    mim_cplx_exp(re, im, &r, &i);
    return cplx_like(z, r, i);
}

mim_val *mim_std_math_csqrt(mim_val *z) {
    double re, im, r, i;
    cplx_arg(z, "sqrt", &re, &im);
    mim_cplx_sqrt(re, im, &r, &i);
    return cplx_like(z, r, i);
}


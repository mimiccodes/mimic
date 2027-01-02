//! Compilation pipeline: load sources → parse → check → LLVM codegen →
//! compile the runtime with the embedded Clang → link with the embedded LLD
//! (see toolchain.rs).

use crate::targets::Target;
use crate::report::Report;
use mimic_check::{Options, Program, SourceFile};
use mimic_syntax::codes as C;
use mimic_project::{MANIFEST, Project, packages};
use mimic_syntax::parser::parse_file;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

pub const RUNTIME_C: &str = include_str!("../../../runtime/mimic_rt.c");
pub const RUNTIME_H: &str = include_str!("../../../runtime/mimic_rt.h");
pub const RUNTIME_NET_C: &str = include_str!("../../../runtime/mimic_net.c");
pub const RUNTIME_STD_C: &str = include_str!("../../../runtime/mimic_std.c");
pub const RUNTIME_SCHED_C: &str = include_str!("../../../runtime/mimic_sched.c");
pub const RUNTIME_IO_C: &str = include_str!("../../../runtime/mimic_io.c");
pub const RUNTIME_UI_C: &str = include_str!("../../../runtime/mimic_ui.c");
pub const RUNTIME_SOCKET_C: &str = include_str!("../../../runtime/mimic_socket.c");
pub const RUNTIME_WINDOW_C: &str = include_str!("../../../runtime/mimic_window.c");
pub const RUNTIME_GPU_C: &str = include_str!("../../../runtime/mimic_gpu.c");
/// wepoll 1.5.8 (BSD-2-Clause): epoll on Windows, for the event loop there
pub const RUNTIME_WEPOLL_C: &str = include_str!("../../../runtime/third_party/wepoll.c");
pub const RUNTIME_JSON_C: &str = include_str!("../../../runtime/mimic_json.c");
pub const RUNTIME_OWN_C: &str = include_str!("../../../runtime/mimic_own.c");
pub const RUNTIME_CPLX_C: &str = include_str!("../../../runtime/mimic_cplx.c");
pub const RUNTIME_DEFLATE_C: &str = include_str!("../../../runtime/mimic_deflate.c");

/// What to compile: a whole project, or a single standalone `.mim` file.
pub enum Input {
    Project(Box<Project>),
    File(PathBuf),
}

impl Input {
    pub fn name(&self) -> String {
        match self {
            Input::Project(p) => p.manifest.name.clone(),
            Input::File(f) => {
                let stem = f.file_stem().map(|s| s.to_string_lossy().replace('-', "_")).unwrap_or_default();
                if mimic_project::valid_ident(&stem) { stem } else { "script".into() }
            }
        }
    }
    /// The executable's name: the package's, or `<package>-<module>` when
    /// another module's `main` is the entry point.
    pub fn exe_name(&self) -> String {
        match self {
            Input::Project(p) if let Some(m) = &p.entry => format!("{}-{m}", p.manifest.name),
            _ => self.name(),
        }
    }
    pub fn is_bin(&self) -> bool {
        match self {
            Input::Project(p) => p.manifest.bin || p.entry.is_some(),
            Input::File(_) => true,
        }
    }
}

#[derive(Clone)]
pub struct Profile {
    pub release: bool,
    /// `--strict-math`: no fused multiply-adds (bit-identical on every CPU).
    pub strict_math: bool,
    /// `--fast-math`: float arithmetic may be regrouped (see Settings).
    pub fast_math: bool,
    /// Compile pure functions to interaction nets (default on).
    pub net: bool,
    pub opt: u8,
    pub leak_check: bool,
    /// `--cpu`: a CPU model to generate code for (`native` = this machine).
    pub cpu: Option<String>,
    /// `--emit-header`: write `<name>.h` declaring the `extern "C" fn`s.
    pub emit_header: bool,
    /// `mimic test`: a binary that runs the tests (with src/test.mim).
    pub tests: bool,
    /// `--shared`: a library as a shared library (.dll, .so, .dylib)
    /// exporting its `extern "C" fn`s, instead of a static archive.
    pub shared: bool,
    /// `mimic profile`: frame pointers everywhere (a release build in
    /// target/profiling/), so the sampler can walk the stack.
    pub frame_pointers: bool,
    /// `mimic test --coverage`: count each line that runs (Settings::coverage).
    pub coverage: bool,
    /// `mimic build --profile`, its first build: the program instrumented
    /// to count its branches, loops and calls (target/instrumented/).
    pub instrument: bool,
    /// Build without the profile stored in the project (`--no-profile`):
    /// a release build otherwise uses it (see pgo.rs).
    pub no_stored_profile: bool,
    /// `mimic build --size`: a release build optimised for size (Settings::size),
    /// its symbols stripped.
    pub size: bool,
}

/// `MIMIC_DEBUG_DISABLE=optimizer` (a comma-separated list): turn a part of
/// the compiler off, for testing (the speed gate's own check).
pub fn debug_disabled(what: &str) -> bool {
    std::env::var("MIMIC_DEBUG_DISABLE").is_ok_and(|v| v.split(',').any(|x| x.trim() == what))
}

impl Profile {
    pub fn for_input(input: &Input, release: bool) -> Profile {
        let cfg = match input {
            Input::Project(p) => p.build.clone(),
            Input::File(_) => mimic_project::BuildConfig::default(),
        };
        let p = if release { cfg.release } else { cfg.debug };
        // a real slowdown on purpose, to show the speed gate catches one
        // (bench/run.py --gate); part of the build's cache key like any opt
        let opt = if debug_disabled("optimizer") { 0 } else { p.opt };
        Profile { release, net: true, opt, leak_check: p.leak_check, cpu: None, emit_header: false, strict_math: p.strict_math, fast_math: false, tests: false, shared: false, frame_pointers: false, coverage: false, instrument: false, no_stored_profile: false, size: false }
    }
    pub fn name(&self) -> &'static str {
        if self.coverage {
            "coverage"
        } else if self.instrument {
            "instrumented"
        } else if self.frame_pointers {
            "profiling"
        } else if self.size {
            "size"
        } else if mimic_ir::verify_opt() {
            // (a directory of its own: the golden tests build the same
            // file with and without `--verify-opt` at once, and one
            // build's objects were linked with the other's)
            if self.release { "release-verify" } else { "debug-verify" }
        } else if self.release {
            "release"
        } else {
            "debug"
        }
    }
}

/// The standard prelude: compiled into every program, visible everywhere.
pub const PRELUDE: &str = concat!("pub module prelude

// Optional values: `let x = find(…) else { return … }` unwraps Some.
pub type Option[T] = Some(T) | None

// Results of operations that can fail: `else` unwraps Ok.
pub type Result[T, E] = Ok(T) | Err(E)

// The value inside, or `default` when there is none:
// `parse_int(s) ▷ unwrap_or(300)`, `get(counts, w) ▷ unwrap_or(0)`.
pub fn unwrap_or[T](o: Option[T], default: T) -> T {
    match o {
        Some(x) => x,
        None => default,
    }
}

// Tests: `expect(…)` in a `test \"…\" { }` block becomes one of these (the
// compiler adds the expression's text and line; runtime/mimic_std.c).
pub extern \"mimic\" ordered {
    fn expect_true(ok: bool, text: str, line: i64)
    fn expect_cmp(op: i64, a: any, b: any, text: str, line: i64)
    // property tests (`test \"…\" for x: i64 { … }`): run cases quietly, count
    // their failed expectations, forget them, report the smallest case
    fn expect_quiet(on: bool)
    fn expect_failures() -> i64
    fn expect_forgive(count: i64)
    fn prop_failed(case: str, line: i64)
}

// Inputs for property tests: mostly small values, sometimes edges and large
// ones; `k` (0 to 99) grows them case by case.
pub fn prop_int(k: i64) -> i64 {
    let r = random::int(0, 10)
    if r == 0 { 0 } else if r < 8 { random::int(0 - k - 3, k + 4) } else { random::int(¯1000000, 1000001) }
}
pub fn prop_float(k: i64) -> f64 {
    if random::int(0, 10) == 0 { 0.0 } else { (random::float() - 0.5) × 2.0 × (1.0 + k × 10.0) }
}
pub fn prop_bool(k: i64) -> bool { random::int(0, 2) == 1 }
pub fn prop_str(k: i64) -> str {
    let letters = [\"a\" \"b\" \"z\" \"A\" \" \" \"1\" \"é\" \"-\"]
    join(⍳ random::int(0, k div 4 + 3) ¨ (i => letters[random::int(0, 8)]), \"\")
}
pub fn prop_list(k: i64, gen) { ⍳ random::int(0, k div 5 + 3) ¨ (i => gen(k)) }
// (`⍬[T]`: an empty list that keeps its element type)
pub fn prop_ints(k: i64) -> [i64] {
    let n = random::int(0, k div 5 + 3)
    if n == 0 { ⍬ } else { ⍳ n ¨ (i => prop_int(k)) }
}
pub fn prop_floats(k: i64) -> [f64] {
    let n = random::int(0, k div 5 + 3)
    if n == 0 { ⍬[f64] } else { ⍳ n ¨ (i => prop_float(k)) }
}
pub fn prop_bools(k: i64) -> [bool] {
    let n = random::int(0, k div 5 + 3)
    if n == 0 { ⍬[bool] } else { ⍳ n ¨ (i => prop_bool(k)) }
}
pub fn prop_strs(k: i64) -> [str] {
    let n = random::int(0, k div 5 + 3)
    if n == 0 { ⍬[str] } else { ⍳ n ¨ (i => prop_str(k)) }
}
// Smaller values, nearest the simplest first.
pub fn prop_shrink_int(x: i64) -> [i64] {
    let cands = [0 (x div 2) (x - (if x > 0 { 1 } else { ¯1 }))]
    unique(cands ⌿ ((∣ cands) < ∣ x))
}
pub fn prop_shrink_float(x: f64) -> [f64] {
    let toward_zero = if x < 0.0 { math::ceil(x) } else { math::floor(x) }
    let cands = [0.0 toward_zero (x / 2.0)]
    unique(cands ⌿ ((∣ cands) < ∣ x))
}
pub fn prop_shrink_bool(x: bool) -> [bool] { if x { [false] } else { [] ⌿ [] } }
pub fn prop_shrink_str(s: str) -> [str] {
    let n = ≢ chars(s)
    if n == 0 { [] ⌿ [] } else { unique([\"\" (join(chars(s) ↑ (n div 2), \"\")) (join(chars(s) ↓ 1, \"\"))]) }
}
pub fn prop_shrink_list_int(xs: [i64]) -> [[i64]] {
    let halved = xs ¨ (v => v div 2)
    if any(halved != xs) { push(prop_shrink_list(xs), halved) } else { prop_shrink_list(xs) }
}
pub fn prop_shrink_list_float(xs: [f64]) -> [[f64]] {
    let halved = xs ¨ (v => if v < 0.0 { math::ceil(v / 2.0) } else { math::floor(v / 2.0) })
    if any(halved != xs) { push(prop_shrink_list(xs), halved) } else { prop_shrink_list(xs) }
}
pub fn prop_shrink_list(xs) {
    let n = ≢ xs
    if n == 0 { [xs] ↓ 1 } else { [xs ↑ 0, xs ↑ (n div 2), xs ↓ (n div 2), xs ↓ 1, xs ↓ ¯1] ⌿ ([0 (n div 2) (n - n div 2) (n - 1) (n - 1)] < n) }
}

// Strings, lists and maps: implemented in Mimic's runtime (runtime/mimic_std.c).
pub extern \"mimic\" {
    fn split(s: str, sep: str) -> [str]
    fn join(parts: any, sep: str) -> str
    fn lines(s: str) -> [str]
    fn chars(s: str) -> [str]
    fn trim(s: str) -> str
    fn trim_start(s: str) -> str
    fn trim_end(s: str) -> str
    fn contains(within: any, part: any) -> bool
    fn starts_with(s: str, prefix: str) -> bool
    fn ends_with(s: str, suffix: str) -> bool
    fn find_index(s: str, part: str) -> i64
    fn replace(s: str, from: str, to: str) -> str
    fn upper(s: str) -> str
    fn lower(s: str) -> str
    fn repeat(s: str, n: i64) -> str
    fn string(v: any) -> str
    fn is_int(s: str) -> bool
    fn to_int(s: str) -> i64
    fn is_float(s: str) -> bool
    fn to_float(s: str) -> f64
    fn push(xs: any, x: any) -> any
    // `e else { … }` (the parser writes these): whether an Option or Result
    // holds a value (Some, Ok), and that value
    fn __has_value(o: any) -> bool
    fn __value_of(o: any) -> any
    fn concat(xs: any, ys: any) -> any
    // `concat(xs, ys, axis: k)` (the checker writes it): along an axis of
    // matrices made by `⥊`, or of lists of rows
    fn __concat_axis(xs: any, ys: any, axis: i64) -> any
    // `a ≡ b` (the checker writes it): whole values equal all the way down
    fn __deep_equal(a: any, b: any) -> bool
    // `b[lo ‥ hi]` of bytes (the checker writes it): those bytes, as bytes
    fn __bytes_slice(xs: [u8], lo: i64, hi: i64) -> [u8]
    // `3j4` (the parser writes it): a complex number from its two parts
    fn __complex(re: f64, im: f64) -> c128
    fn sort(xs: any) -> any
    fn has(m: any, key: any) -> bool
    fn put(m: any, key: any, value: any) -> any
    fn map_of(keys: any, values: any) -> any
    fn remove(m: any, key: any) -> any
    fn keys(m: any) -> any
    fn values(m: any) -> any
    fn char_code(s: str) -> i64
    fn char_of(code: i64) -> str
    fn words(s: str) -> [str]
    fn slice(s: str, from: i64, to: i64) -> str
    fn format(value: any, spec: str) -> str
    fn text_pad_start(s: str, width: i64, fill: str) -> str
    fn text_pad_end(s: str, width: i64, fill: str) -> str
    fn is_int_base(s: str, base: i64) -> bool
    fn to_int_base(s: str, base: i64) -> i64
    fn sort_index(keys: any) -> [i64]
    fn __sort_index_down(keys: any) -> [i64]
    fn group(keys: any, xs: any) -> any
}

// A broken `requires` or `ensures` (debug builds and tests): stops the
// program with what was promised. Pure, like a bounds check, so functions
// with contracts still run in parallel.
// flatten's fast way (see runtime/mimic_std.c): private to the prelude
extern \"mimic\" pure {
    // `keys ⌸ values ▷ +/` and the like (op: 0 +/, 1 ⌈/, 2 ⌊/, 3 ×/, 4
    // the count): a table per core, merged in order (mimic_check::glyph_runs)
    fn group_reduce(keys: any, values: any, op: any) -> any
    fn flat_plain(xss: any) -> bool
    fn concat_plain(xss: any) -> [any]
}

pub extern \"mimic\" pure {
    fn contract_failed(message: str)
}

// Stopping: `panic(\"why\")` ends the program with a message (status 101).
pub extern \"mimic\" sync {
    fn panic(message: str)
}

// Stop with `message` unless `ok` holds.
pub fn assert(ok: bool, message: str = \"assertion failed\") {
    if not ok { panic(message) }
}

// ---- collections -------------------------------------------------------------

// The distinct elements of `xs`, in order of first appearance.
pub fn unique(xs) { keys(map_of(xs, xs)) }

// `xs` ordered by `key(x)`; equal keys keep their order. `descending: true`
// for the largest first.
pub fn sort_by(xs, key, descending: bool = false) {
    if descending {
        // (sorted from the end, then turned round: equal keys keep their
        // order, as ascending)
        let r = ⌽ xs
        ⌽ (sort_index(r ¨ key) ¨ (i => r[i]))
    } else {
        sort_index(xs ¨ key) ¨ (i => xs[i])
    }
}

// Pairs of elements at the same position, as long as the shorter list.
pub fn zip(a, b) {
    let n = (≢ a) ⌊ (≢ b)
    ⍳ n ¨ (i => (a[i], b[i]))
}

// Each element with its position: [(0, x0) (1, x1) …].
pub fn enumerate(xs) { ⍳ (≢ xs) ¨ (i => (i, xs[i])) }

// Is any (or every) element of a list of bools true? `any(xs > 2)`. Of
// a matrix, of each row (`∨/`, `∧/`, as `+/` sums each row); of numbers,
// whether they are not 0. (Counting the falses, not comparing the trues
// with `≢ mask`, the number of rows of a matrix: `∧/` of a 3 × 2 matrix
// was true only for rows of 3 trues, so never.)
pub fn any(mask) { (+/ (mask != false)) > 0 }
pub fn all(mask) { (+/ (mask == false)) == 0 }

// How many elements `f` says yes to.
pub fn count(xs, f) { +/ (xs ¨ f) }

// `f(acc, x)` for each element in order, `acc` starting at `start`: the
// last `acc` (`start` for an empty list). The state may be of another type
// than the elements: `fold(words, (n, w) => n + ≢ w, 0)` counts letters.
// (`/` folds with an operator, `gather(f)` with a function of two elements.)
pub fn fold(xs, f, start) {
    let mut acc = start
    for x in xs {
        acc = f(acc, x)
    }
    acc
}

// A map from each `f(x)` to the elements with that value, in order.
pub fn group_by(xs, f) { group(xs ¨ f, xs) }

// One list from a list of lists. Linear: each element is placed once, in
// parallel (each list's start from a running sum of the lengths, and each
// position's list by replicating the list numbers), where joining the lists
// two at a time copied the growing result again for every list.
pub fn flatten(xss) {
    let m = ≢ xss
    if m == 0 { [] } else if flat_plain(xss) { concat_plain(xss) } else {
        let lens = xss ¨ (x => ≢ x)
        let ends = lens ▷ trail(+)
        let owner = ⍳ m ⌿ lens
        ⍳ ends[m - 1] ¨ (k => {
            let o = owner[k]
            xss[o][k - ends[o] + lens[o]]
        })
    }
}

// The element with the smallest (largest) `f(x)`, or `None` for no elements.
pub fn min_by(xs, f) {
    if (≢ xs) == 0 { None } else { Some(xs[sort_index(xs ¨ f)[0]]) }
}
pub fn max_by(xs, f) {
    if (≢ xs) == 0 { None } else {
        let order = sort_index(xs ¨ f)
        Some(xs[order[(≢ order) - 1]])
    }
}

// `x` kept between `lo` and `hi` (elementwise on lists).
pub fn clamp(x, lo, hi) { (lo ⌈ x) ⌊ hi }

// A map from a list of (key, value) pairs; a later key wins.
pub fn to_map(pairs) { map_of(pairs ¨ (p => p.0), pairs ¨ (p => p.1)) }

// ---- the array core's glyphs ----------------------------------------------
// What the compiler writes for `⍋ ⍒ ⍸ ∊ ⊐ ⊇ ⌸ » « ⊖ ⊤ ⊥ √`, `xs[is]` and
// `xs[is] = vs`, chosen by their arguments' types (mimic_check::glyphs).

pub fn __glyph_grade_up(xs) { sort_index(xs) }
// (largest first, equal elements in their order)
pub fn __glyph_grade_down(xs) { __sort_index_down(xs) }
pub fn __glyph_where(mask) { ⍳ (≢ mask) ⌿ mask }
pub fn __glyph_in(xs, ys) {
    let seen = map_of(ys, ys)
    xs ¨ (x => has(seen, x))
}
pub fn __glyph_in_text(xs, text) { xs ¨ (x => contains(text, x)) }
pub fn __glyph_in_one(x, ys) { contains(ys, x) }
pub fn __glyph_index_of(xs, ys) {
    let n = ≢ xs
    // (from the end: the first position is written last, and wins)
    let at = map_of(⌽ xs, ⌽ (⍳ n))
    ys ¨ (y => if has(at, y) { at[y] } else { n })
}
pub fn __glyph_index_of_one(xs, y) {
    let n = ≢ xs
    let mut i = 0
    while i < n and xs[i] != y { i += 1 }
    i
}
pub fn __glyph_select(xs, is) { is ¨ (i => xs[i]) }
pub fn __glyph_scatter(xs, is, vs) {
    let mut out = xs
    for k in 0 ‥ (≢ is) { out[is[k]] = vs[k] }
    out
}
pub fn __glyph_scatter_one(xs, is, v) {
    let mut out = xs
    for k in 0 ‥ (≢ is) { out[is[k]] = v }
    out
}
// right by n (left when n < 0), `fill` where nothing comes in
pub fn __glyph_shift(xs, n, fill) {
    let k = ≢ xs
    ⍳ k ¨ (i => if i - n >= 0 and i - n < k { xs[i - n] } else { fill })
}
pub fn __glyph_rotate(xs, n) {
    let k = ≢ xs
    ⍳ k ¨ (i => xs[(i + n) % k])
}
// the last radix the least significant digit; a radix of 0 keeps the rest
pub fn __glyph_encode(radices, x) {
    let n = ≢ radices
    let mut out = radices ¨ (r => 0)
    let mut v = x
    for k in 0 ‥ n {
        let i = n - 1 - k
        let r = radices[i]
        if r == 0 {
            out[i] = v
            v = 0
        } else {
            out[i] = v % r
            v = v div r
        }
    }
    out
}
pub fn __glyph_encode_each(radices, xs) { xs ¨ (x => __glyph_encode(radices, x)) }
pub fn __glyph_decode_base(base, digits) {
    let mut v = 0
    for d in digits { v = v * base + d }
    v
}
pub fn __glyph_decode_mixed(radices, digits) {
    let mut v = 0
    for k in 0 ‥ (≢ digits) { v = v * radices[k] + digits[k] }
    v
}
pub fn __glyph_sqrt(x) { x ¨ (v => math::sqrt(v)) }
// concat(a, b, axis: 1) of two lists of rows (types known): each pair of
// rows joined, the rows in parallel
pub fn __concat_columns(a, b) {
    let n = ≢ a
    let m = ≢ b
    if n != m { panic(\"concat: along axis 1 both sides need as many rows ({n} and {m})\") }
    ⍳ n ¨ (i => concat(a[i], b[i]))
}

// ---- ∘. ∙ ⍤ ⌹ ---------------------------------------------------------------
// The outer and inner products, cells of a rank and solving, as the
// compiler writes them (mimic_check::products). A matrix is a list of rows
// here; one made by `⥊` is turned into its rows first.

// xs ∘.f ys: f of every pair, a row for each of xs
pub fn __glyph_outer(xs, f, ys) { xs ¨ (x => ys ¨ (y => f(x, y))) }
// (f an operator on numbers: each row one operation on the whole of ys)
pub fn __glyph_outer_rows(xs, f, ys) { xs ¨ (x => f(x, ys)) }

// g of each pair of two vectors of the same length
pub fn __glyph_zip_with(a, g, b) {
    let n = ≢ a
    let k = ≢ b
    if n != k { panic(\"∙ (inner_product): the vectors' lengths differ ({n} and {k})\") }
    ⍳ n ¨ (i => g(a[i], b[i]))
}
// the number of columns of a f∙g b, once a's rows are seen to have as many
// numbers as b has rows, and b's rows to be as long as each other
pub fn __glyph_inner_width(a, b) {
    let k = ≢ b
    for row in a {
        let w = ≢ row
        if w != k { panic(\"∙ (inner_product): a row of the left matrix has {w} numbers, the right matrix {k} rows\") }
    }
    let m = if k == 0 { 0 } else { ≢ b[0] }
    for row in b {
        let w = ≢ row
        if w != m { panic(\"∙ (inner_product): the right matrix's rows differ in length ({m} and {w})\") }
    }
    m
}
// a +∙× b of two lists of rows: the matrix product, by `⊠` (the platform's
// BLAS for floats, else Mimic's own kernel on all cores)
pub fn __glyph_matmul_rows(a, b) {
    let m = __glyph_inner_width(a, b)
    let p = __glyph_matrix_of(a, ≢ b) ⊠ __glyph_matrix_of(b, m)
    ⍳ (≢ a) ¨ (i => p[i])
}
// rows of k numbers as a matrix the runtime knows the shape of
pub fn __glyph_matrix_of(rows, k) { flatten(rows) ⥊ [≢ rows, k] }
pub fn __glyph_matrix(rows) { __glyph_matrix_of(rows, if ≢ rows == 0 { 0 } else { ≢ rows[0] }) }
// a f∙g b of two lists of rows, f and g operators: each row of the result
// made a whole row at a time (`first` is `x g row`, `step` is
// `acc f (x g row)`), the rows in parallel
pub fn __glyph_inner_rows_op(a, first, step, b) {
    __glyph_inner_width(a, b)
    let k = ≢ b
    // (no rows in b: a's rows are as empty as the result's)
    if k == 0 {
        a
    } else {
        a ¨ (row => {
            let mut acc = first(row[0], b[0])
            for p in 1 ‥ k { acc = step(acc, row[p], b[p]) }
            acc
        })
    }
}
// a f∙g b of two lists of rows, any functions: f folds left to right
pub fn __glyph_inner_rows(a, f, g, b) {
    let m = __glyph_inner_width(a, b)
    let k = ≢ b
    a ¨ (row => ⍳ m ¨ (j => {
        let mut acc = g(row[0], b[0][j])
        for p in 1 ‥ k { acc = f(acc, g(row[p], b[p][j])) }
        acc
    }))
}
// a list of rows and a vector: each row's inner product with it (h)
pub fn __glyph_inner_rows_vec(a, h, v) { a ¨ (row => h(row, v)) }
// a matrix made by `⥊` as its rows; a list (of rows, or a vector) as it is
pub fn __glyph_rows_of(m) { if ≢ (⍴ m) == 2 { ⍳ (≢ m) ¨ (i => m[i]) } else { m } }
// is m a matrix: made by `⥊`, or a list of lists?
pub fn __glyph_is_matrix(m) { ≢ (⍴ m) == 2 or (≢ m > 0 and ≢ (⍴ m[0]) == 1) }
// a f∙g b when the shapes are known only now
pub fn __glyph_inner_dyn(a, f, g, b) {
    let ma = __glyph_is_matrix(a)
    let mb = __glyph_is_matrix(b)
    if ma and mb {
        let r = __glyph_inner_rows(__glyph_rows_of(a), f, g, __glyph_rows_of(b))
        if ≢ (⍴ a) == 2 or ≢ (⍴ b) == 2 { __glyph_matrix(r) } else { r }
    } else if ma {
        __glyph_rows_of(a) ¨ (row => gather(__glyph_zip_with(row, g, b), f))
    } else if mb {
        __glyph_inner_rows([a], f, g, __glyph_rows_of(b))[0]
    } else {
        gather(__glyph_zip_with(a, g, b), f)
    }
}

// m ⍤ k for a matrix made by `⥊` (or any array the runtime knows the
// shape of): its cells of rank k, a list (k < 0: rank of m + k)
pub fn __glyph_cells(m, k) {
    let dims = ⍴ m
    let r = ≢ dims
    let c = if k < 0 { 0 ⌈ (r + k) } else { k ⌊ r }
    if c == r {
        [m]
    } else {
        let lead = ×/ (dims ↑ (r - c))
        if c == 0 {
            m ⥊ [lead]
        } else {
            let cells = m ⥊ concat([lead], dims ↓ (r - c))
            ⍳ lead ¨ (i => cells[i])
        }
    }
}

// the order of a square matrix (a list of rows)
pub fn __glyph_order(a) {
    let n = ≢ a
    for row in a {
        let w = ≢ row
        if w != n { panic(\"⌹ (matdiv) needs a square matrix: {n} rows, one of them {w} numbers long\") }
    }
    n
}
// b ⌹ a: x where a ⊠ x is b (LU with partial pivoting, linalg's; a pivot
// too small next to the matrix's largest number means it is singular)
pub fn __glyph_solve(a, b) {
    let n = __glyph_order(a)
    let k = ≢ b
    if k != n { panic(\"⌹ (matdiv): the matrix has {n} rows, the right-hand side {k} numbers\") }
    linalg::__solve_as(a, b, \"⌹ (matdiv)\")
}
// b ⌹ a for b a matrix: each of b's columns solved
pub fn __glyph_solve_many(a, b) {
    let n = __glyph_order(a)
    let k = ≢ b
    if k != n { panic(\"⌹ (matdiv): the matrix has {n} rows, the right-hand side {k}\") }
    linalg::__solve_as(a, b, \"⌹ (matdiv)\")
}
// ⌹ a: the inverse
pub fn __glyph_inverse(a) {
    __glyph_order(a)
    linalg::__inv_as(a, \"⌹ (matdiv)\")
}
// ⌹ for shapes known only now: a matrix made by `⥊` gives one back
pub fn __glyph_inverse_dyn(a) {
    let x = __glyph_inverse(__glyph_rows_of(a))
    if ≢ (⍴ a) == 2 { __glyph_matrix(x) } else { x }
}
// b ⌹ a for b a vector and a a matrix made by `⥊` (or not known): a vector
pub fn __glyph_solve_vec(a, b) { linalg::__solve_as(a, b, \"⌹ (matdiv)\") }
pub fn __glyph_solve_dyn(a, b) {
    if __glyph_is_matrix(b) {
        let x = __glyph_solve_many(__glyph_rows_of(a), __glyph_rows_of(b))
        if ≢ (⍴ a) == 2 or ≢ (⍴ b) == 2 { __glyph_matrix(x) } else { x }
    } else {
        __glyph_solve(__glyph_rows_of(a), b)
    }
}

// ---- ⊗ † (0.4.6) -------------------------------------------------------------
// a ⊗ b: the tensor (Kronecker) product. Two vectors: every product, a's
// index the slower (≢ a × ≢ b numbers); two matrices (lists of rows, or made
// by `⥊`): each number of a times the whole of b, in blocks; a matrix and a
// vector: the vector as a matrix of one row. (Two numbers: their product,
// written by the checker.)
pub fn __glyph_kron(a, b) {
    let ma = __glyph_is_matrix(a)
    let mb = __glyph_is_matrix(b)
    if ≢ (⍴ a) == 0 or ≢ (⍴ b) == 0 {
        a * b
    } else if ma or mb {
        let x = if ma { __glyph_rows_of(a) } else { [a] }
        let y = if mb { __glyph_rows_of(b) } else { [b] }
        let p = ≢ y
        let r = ⍳ (≢ x * p) ¨ (i => flatten(x[i div p] ¨ (v => v * y[i % p])))
        if ≢ (⍴ a) == 2 or ≢ (⍴ b) == 2 { __glyph_matrix(r) } else { r }
    } else {
        flatten(a ¨ (v => v * b))
    }
}
// ⍉ m of a list of rows: its columns as rows (all rows as long as the first)
pub fn __glyph_transpose_rows(m) {
    let n = ≢ m
    let k = if n == 0 { 0 } else { ≢ m[0] }
    for row in m {
        let w = ≢ row
        if w != k { panic(\"⍉ (transpose): the rows differ in length ({k} and {w})\") }
    }
    ⍳ k ¨ (j => m ¨ (row => row[j]))
}
// † m: the conjugate transpose (for real numbers ⍉ m). A list of rows: its
// columns as rows; a matrix made by `⥊`: ⍉ m; a vector or a number: each
// conjugated.
pub fn __glyph_adjoint(m) {
    if ≢ (⍴ m) == 0 {
        math::conj(m)
    } else if ≢ (⍴ m) == 2 {
        ⍉ m ¨ (z => math::conj(z))
    } else if __glyph_is_matrix(m) {
        let n = ≢ m
        let k = if n == 0 { 0 } else { ≢ m[0] }
        for row in m {
            let w = ≢ row
            if w != k { panic(\"† (adjoint): the rows differ in length ({k} and {w})\") }
        }
        __glyph_transpose_rows(m) ¨ (row => row ¨ (z => math::conj(z)))
    } else {
        m ¨ (z => math::conj(z))
    }
}

// Sets: a map from each element to true, so `has` is fast and order is kept.
pub module set {
    pub fn of(xs) { map_of(xs, xs ¨ (x => true)) }
    pub fn has(s, x) { super::has(s, x) }
    pub fn add(s, x) { put(s, x, true) }
    pub fn remove(s, x) { super::remove(s, x) }
    pub fn items(s) { keys(s) }
    pub fn size(s) { ≢ keys(s) }
    pub fn union(a, b) { of(concat(keys(a), keys(b))) }
    pub fn intersection(a, b) {
        let xs = keys(a)
        of(xs ⌿ (xs ¨ (x => super::has(b, x))))
    }
    pub fn difference(a, b) {
        let xs = keys(a)
        of(xs ⌿ (xs ¨ (x => not super::has(b, x))))
    }
}

// ---- ⍷ and ↕ (mimic_check::glyph_runs) -------------------------------------

// Does `pat` start at `i` of `xs`? (compared up to the first difference)
pub fn __glyph_run_at(pat, xs, i) {
    let m = ≢ pat
    if i + m > ≢ xs { false } else {
        let mut j = 0
        while j < m and xs[i + j] == pat[j] { j += 1 }
        j == m
    }
}
// pat ⍷ xs: where pat starts as a run in xs (a mask as long as xs)
pub fn __glyph_occurs(pat, xs) { ⍳ (≢ xs) ¨ (i => __glyph_run_at(pat, xs, i)) }
// the standard library's, under names a program's own functions cannot hide
pub fn __glyph_text_slice(s, a, b) { slice(s, a, b) }
pub fn __glyph_concat(xs, ys) { concat(xs, ys) }
// keys ⌸ values ▷ +/ (⌈/ ⌊/ ×/, the count): the runtime's, a table per core
pub fn __glyph_group_reduce(ks, vs, op) { group_reduce(ks, vs, op) }
// xs ↕ n: every run of n neighbours, as many as ≢ xs - n + 1 (none when
// n is longer than xs)
pub fn __glyph_windows(xs, n) { ⍳ (0 ⌈ ((≢ xs) - n + 1)) ¨ (i => ⍳ n ¨ (j => xs[i + j])) }
pub fn __glyph_windows_text(s, n) { ⍳ (0 ⌈ ((≢ s) - n + 1)) ¨ (i => slice(s, i, i + n)) }

// `s` widened to `width` characters with `fill` in front (or after).
pub fn pad_start(s: str, width: i64, fill: str = \" \") -> str { text_pad_start(s, width, fill) }
pub fn pad_end(s: str, width: i64, fill: str = \" \") -> str { text_pad_end(s, width, fill) }

// `Some(byte index)` of the first occurrence of `part`, or `None`.
pub fn find(s: str, part: str) {
    let i = find_index(s, part)
    if i < 0 { None } else { Some(i) }
}

// `Some(n)` when `s` is an integer (in `base`, 2 to 36), else `None`.
pub fn parse_int(s: str, base: i64 = 10) {
    if base == 10 {
        if is_int(s) { Some(to_int(s)) } else { None }
    } else {
        if is_int_base(s, base) { Some(to_int_base(s, base)) } else { None }
    }
}

// `Some(x)` when `s` is a number, else `None`.
pub fn parse_float(s: str) {
    if is_float(s) { Some(to_float(s)) } else { None }
}

// `Some(m[key])` when the map has the key, else `None`.
pub fn get(m, key) {
    if has(m, key) { Some(m[key]) } else { None }
}

// ---- standard modules ------------------------------------------------------
// Used by path from any file, no import needed (`fs::read(p)`); `use fs::read`
// gives a short name. A module of the program with the same name comes first.
// Each extern block says what its functions do (docs/ffi.md):
//   pure        no effects
//   concurrent  may overlap (reads, waiting): implicit futures, parallel ¨
//   ordered     in program order, changes nothing others read (printing)
//   sync        changes shared state: pending futures finish first
// (runtime/mimic_io.c, runtime/mimic_socket.c)

// Files and directories.
pub module fs {
    pub extern \"mimic\" concurrent {
        fn read(path: str) -> Result[str, str]
        fn size(path: str) -> Result[i64, str]
        fn list_dir(path: str) -> Result[[str], str]
        fn exists(path: str) -> bool
        fn is_file(path: str) -> bool
        fn is_dir(path: str) -> bool
        fn current_dir() -> str
        fn temp_dir() -> str
    }

    pub extern \"mimic\" concurrent {
        fn read_bytes(path: str) -> Result[[u8], str]
        // every file below `path`, as paths relative to it, sorted
        fn walk(path: str) -> Result[[str], str]
        // when the file last changed (ns since 1970, like time::now)
        fn modified(path: str) -> Result[i64, str]
    }

    pub extern \"mimic\" sync {
        fn write_bytes(path: str, data: [u8]) -> Result[i64, str]
        fn write(path: str, text: str) -> Result[i64, str]
        fn append(path: str, text: str) -> Result[i64, str]
        fn copy(from: str, to: str) -> Result[i64, str]
        fn rename(from: str, to: str) -> Result[bool, str]
        fn remove(path: str) -> Result[bool, str]
        fn make_dir(path: str) -> Result[bool, str]
    }
}

// Bytes: `[u8]` arrays, one byte per element (each reads as an i64).
pub module bytes {
    pub extern \"mimic\" pure {
        fn from(values: [i64]) -> [u8]
        // Err naming the first value outside 0 … 255, instead of stopping
        fn try_from(values: [i64]) -> Result[[u8], str]
        // each value limited to 0 … 255 (a float rounded to the nearest)
        fn clamped(values: any) -> [u8]
        fn of_text(text: str) -> [u8]
        fn to_text(data: [u8]) -> Result[str, str]
        fn hex(data: [u8]) -> str
        fn from_hex(text: str) -> Result[[u8], str]
        fn base64(data: [u8]) -> str
        fn from_base64(text: str) -> Result[[u8], str]
        // floats as 8 bytes each, little-endian, and back (exact)
        fn of_f64s(values: [f64]) -> [u8]
        fn to_f64s(data: [u8]) -> [f64]
    }
}

// Paths as text: pure.
pub module path {
    pub extern \"mimic\" pure {
        fn join(a: str, b: str) -> str
        fn file_name(path: str) -> str
        fn parent(path: str) -> str
        fn extension(path: str) -> str
        fn stem(path: str) -> str
    }
}

// Standard input and standard error (`print` writes standard output).
pub module io {
    pub extern \"mimic\" ordered {
        fn read_line() -> Option[str]
        fn read_input() -> str
        fn eprint(value: any)
        // like print, without the newline (shown at once on a terminal)
        fn write(value: any)
        fn flush()
        fn read_char() -> Option[str]
        fn read_bytes(n: i64) -> [u8]
    }
}

// The terminal: raw mode, size, keys, the cursor (ANSI codes; on Windows too).
pub module term {
    pub type Size = { columns: i64, rows: i64 }

    pub extern \"mimic\" ordered {
        // no echo, no line editing: keys arrive one at a time (Ctrl-C still works)
        fn raw(on: bool) -> Result[bool, str]
        fn size() -> Option[Size]
        // 0 standard input, 1 standard output, 2 standard error
        fn is_terminal(stream: i64) -> bool
        // \"up\", \"enter\", \"ctrl-c\", … or the character typed
        fn read_key() -> Option[str]
        // the same, or None when no key comes within `ms` milliseconds
        fn poll_key(ms: i64) -> Option[str]
        fn clear()
        // from 0, the top left
        fn move_to(column: i64, row: i64)
        fn show_cursor(on: bool)
        fn alternate_screen(on: bool)
    }
}

// The program and its process: arguments, environment, other programs.
pub module os {
    // What a finished program left behind.
    pub type Output = { status: i64, stdout: str, stderr: str }

    pub extern \"mimic\" concurrent {
        fn args() -> [str]
        fn env(name: str) -> Option[str]
        // every environment variable: a map from name to value
        fn env_all() -> any
        fn pid() -> i64
    }

    pub extern \"mimic\" ordered {
        fn exit(code: i64)
    }

    pub extern \"mimic\" sync {
        fn set_env(name: str, value: str) -> Result[bool, str]
        fn unset_env(name: str) -> Result[bool, str]
        fn run(program: str, arguments: [str]) -> Result[Output, str]
        // the same, in the working directory `dir` (a relative program
        // path, like ./tool, is found from there)
        fn run_in(dir: str, program: str, arguments: [str]) -> Result[Output, str]
        // Run a command line through the system shell: /bin/sh -c, or
        // cmd.exe /c on Windows.
        fn shell(command: str) -> Result[Output, str]
        // Ctrl-C calls `handler` (on a thread of its own) instead of stopping
        fn on_interrupt(handler: fn())
    }
}

// Clocks and dates. Instants and durations are i64 nanoseconds.
pub module time {
    // weekday: 1 = Monday … 7 = Sunday; utc_offset in seconds
    pub type DateTime = {
        year: i64, month: i64, day: i64,
        hour: i64, minute: i64, second: i64, nanosecond: i64,
        weekday: i64, utc_offset: i64,
    }

    pub extern \"mimic\" concurrent {
        fn now() -> i64
        fn clock() -> i64
        fn sleep(duration: i64)
        fn local(t: i64) -> DateTime
    }

    pub extern \"mimic\" pure {
        fn utc(t: i64) -> DateTime
        fn format_iso(t: i64) -> str
        fn format_pattern(t: i64, pattern: str) -> str
        fn timestamp(year: i64, month: i64, day: i64, hour: i64, minute: i64, second: i64) -> i64
    }

    // ISO 8601 in UTC, or by a pattern: %Y %m %d %H %M %S %f (ms) %j %a %A %b %B %y %I %p %%
    pub fn format(t: i64, pattern: str = \"\") -> str {
        if pattern == \"\" { format_iso(t) } else { format_pattern(t, pattern) }
    }
}

// Random numbers (xoshiro256**, seeded from the system, one per thread).
pub module random {
    pub extern \"mimic\" ordered {
        fn float() -> f64
        fn int(lo: i64, hi: i64) -> i64
        fn seed(n: i64)
        fn permutation(n: i64) -> [i64]
    }

    // One element at random, or `None` for no elements.
    pub fn choice(xs) {
        if (≢ xs) == 0 { None } else { Some(xs[int(0, ≢ xs)]) }
    }

    // The elements in a random order.
    pub fn shuffle(xs) { permutation(≢ xs) ¨ (i => xs[i]) }

    // The `i`-th number from `seed`, the same on every core and every run,
    // with no state: `⍳ n ¨ (i => random::at(seed, i))` makes `n` numbers
    // in parallel. A number in `[0, 2^63)` (SplitMix64 on a counter).
    pub fn at(seed: i64, i: i64) -> i64 {
        let z0 = seed × ¯3335678366873096957 + (i + 1) × ¯7046029254386353131
        let z1 = (z0 ^ (z0 >>> 30)) × ¯4658895280553007687
        let z2 = (z1 ^ (z1 >>> 27)) × ¯7723592293110705685
        (z2 ^ (z2 >>> 31)) >>> 1
    }

    // `at` as a float in `[0, 1)`.
    pub fn at_float(seed: i64, i: i64) -> f64 { (at(seed, i) >>> 10) × 0.00000000000000011102230246251565 }
}

// JSON text ↔ values: `json::encode(user)`, `json::decode[User](text)`,
// `json::parse(text)` for an untyped tree to match on.
pub module json {
    // An untyped JSON value.
    pub type Value =
        | Null
        | Bool(bool)
        | Number(f64)
        | Text(str)
        | List([Value])
        | Object([str: Value])

    pub extern \"mimic\" pure {
        fn encode(value: any) -> str
        fn encode_pretty(value: any) -> str
        fn parse(text: str) -> Result[Value, str]
        fn decode[T](text: str) -> Result[T, str]
    }
}

// Channels between tasks: `let (tx, rx) = chan::new[str]()`. `send` never
// waits; `receive` waits for a value, or returns None once the channel is
// closed and empty. Tasks are implicit futures (`let t = worker(rx)`) and
// server handlers.
pub module chan {
    pub type Sender[T] = { id: i64 }
    pub type Receiver[T] = { id: i64 }

    pub extern \"mimic\" concurrent {
        fn new[T]() -> (Sender[T], Receiver[T])
        fn bounded[T](capacity: i64) -> (Sender[T], Receiver[T])
        fn send[T](tx: Sender[T], value: T) -> bool
        fn receive[T](rx: Receiver[T]) -> Option[T]
        fn try_receive[T](rx: Receiver[T]) -> Option[T]
        fn close[T](tx: Sender[T])
    }
}

// WebSockets: `ws::connect(url)` (ws:// and wss://), `ws::serve(port, handler)`.
// Sends on one socket are never interleaved; pings are answered for you.
pub module ws {
    pub type Socket = { id: i64 }

    // A received message. `Closed` when the other side has closed.
    pub type Message = Text(str) | Binary([u8]) | Closed

    pub extern \"mimic\" concurrent {
        fn connect(url: str) -> Result[Socket, str]
        fn send(socket: Socket, text: str) -> Result[i64, str]
        fn send_bytes(socket: Socket, data: [u8]) -> Result[i64, str]
        fn receive(socket: Socket) -> Result[Message, str]
        fn close(socket: Socket)
        // one call of `handler` per connection (in parallel when the
        // handler's effects may overlap); the socket closes when it returns
        fn serve(port: i64, handler: fn(Socket)) -> Result[i64, str]
        fn serve_connections(port: i64, handler: fn(Socket), count: i64) -> Result[i64, str]
        fn serve_tls(port: i64, handler: fn(Socket), identity: tls::Identity) -> Result[i64, str]
        fn serve_tls_connections(port: i64, handler: fn(Socket), identity: tls::Identity, count: i64) -> Result[i64, str]
    }
}

// ---- networking: the `tcp` and `http` modules ------------------------------

// TCP sockets: `tcp::connect(host, port)`, … (in program order).
pub module tcp {
    pub type Socket = { fd: i64 }
    pub type Listener = { fd: i64, port: i64 }

    pub extern \"mimic\" ordered {
        fn connect(host: str, port: i64) -> Result[Socket, str]
        fn listen(port: i64) -> Result[Listener, str]
        fn accept(listener: Listener) -> Result[Socket, str]
        fn send(socket: Socket, text: str) -> Result[i64, str]
        fn receive(socket: Socket, limit: i64) -> Result[str, str]
        fn send_bytes(socket: Socket, data: [u8]) -> Result[i64, str]
        fn receive_bytes(socket: Socket, limit: i64) -> Result[[u8], str]
        fn close(socket: any)
    }
}

// TLS: `tls::identity(cert_pem, key_pem)` for servers (`http::serve_tls`,
// `ws::serve_tls`, `tls::accept`), and encrypted TCP streams with
// `tls::connect(host, port)`.
pub module tls {
    // A certificate (chain) and its private key, loaded once.
    pub type Identity = { id: i64 }
    // An encrypted connection.
    pub type Stream = { id: i64 }

    pub extern \"mimic\" concurrent {
        fn self_signed(host: str) -> Result[(str, str), str]
        fn identity(cert: str, key: str) -> Result[Identity, str]
        fn connect(host: str, port: i64) -> Result[Stream, str]
        fn connect_trusting(host: str, port: i64, cert: str) -> Result[Stream, str]
        fn accept(listener: tcp::Listener, identity: Identity) -> Result[Stream, str]
        fn send(stream: Stream, text: str) -> Result[i64, str]
        fn send_bytes(stream: Stream, data: [u8]) -> Result[i64, str]
        fn receive(stream: Stream, limit: i64) -> Result[str, str]
        fn receive_bytes(stream: Stream, limit: i64) -> Result[[u8], str]
        fn close(stream: Stream)
    }
}

// UDP: `udp::bind(port)`, `udp::send(socket, host, port, text)`, `udp::receive(socket)`.
// Datagrams over IPv4; packets may be lost or arrive out of order.
pub module udp {
    pub type Socket = { fd: i64, port: i64 }
    // One received packet: its bytes (also as text) and who sent it.
    pub type Packet = { data: [u8], text: str, host: str, port: i64 }

    pub extern \"mimic\" concurrent {
        fn bind(port: i64) -> Result[Socket, str]
        fn send(socket: Socket, host: str, port: i64, text: str) -> Result[i64, str]
        fn send_bytes(socket: Socket, host: str, port: i64, data: [u8]) -> Result[i64, str]
        fn receive(socket: Socket) -> Result[Packet, str]
        fn receive_within(socket: Socket, timeout: i64) -> Result[Packet, str]
        fn close(socket: Socket)
    }
}

// HTTP: `http::fetch(url)`, `http::serve(port, handler)`, …
pub module http {
    // A request as a server receives it. Header names are lower case.
    pub type Request = { method: str, path: str, query: str, headers: [str: str], body: str }

    // A response (what a server sends and what a client receives).
    pub type Response = { status: i64, headers: [str: str], body: str }

    // Requests overlap (`let a = http::fetch(u1)` and `let b = http::fetch(u2)`
    // are in flight together); a server runs its handler in parallel when the
    // handler's effects may overlap, else one request at a time, in order.
    pub extern \"mimic\" concurrent {
        fn fetch(url: str) -> Result[Response, str]
        fn request(method: str, url: str, headers: [str: str], body: str) -> Result[Response, str]
        fn serve(port: i64, handler: fn(Request) -> Response) -> Result[i64, str]
        fn serve_requests(port: i64, handler: fn(Request) -> Response, count: i64) -> Result[i64, str]
        fn serve_tls(port: i64, handler: fn(Request) -> Response, identity: tls::Identity) -> Result[i64, str]
        fn serve_tls_requests(port: i64, handler: fn(Request) -> Response, identity: tls::Identity, count: i64) -> Result[i64, str]
    }

    pub fn respond(status: i64, body: str) -> Response {
        Response { status: status, headers: [\"content-type\": \"text/plain; charset=utf-8\"], body: body }
    }

    pub fn ok(body: str) -> Response { respond(200, body) }

    pub fn not_found() -> Response { respond(404, \"not found\") }

    // A 200 response with `value` as JSON.
    pub fn json(value: any) -> Response {
        Response { status: 200, headers: [\"content-type\": \"application/json\"], body: super::json::encode(value) }
    }
}

", include_str!("../../../runtime/math.mim"), include_str!("../../../runtime/linalg.mim"), include_str!("../../../runtime/stats.mim"), include_str!("../../../runtime/hash.mim"), include_str!("../../../runtime/text.mim"), include_str!("../../../runtime/graph.mim"), include_str!("../../../runtime/order.mim"), include_str!("../../../runtime/parse.mim"), include_str!("../../../runtime/compress.mim"), include_str!("../../../runtime/color.mim"), include_str!("../../../runtime/ui.mim"));

pub fn prelude_file() -> SourceFile {
    let key = PathBuf::from("<prelude>");
    if let Some(sf) = sources::parsed(&key, PRELUDE, "std", "<prelude>") {
        return sf;
    }
    let parts = std_parts();
    let ast = parts.file(|_| true).unwrap_or_else(|| parse_file(PRELUDE).expect("the prelude parses"));
    let sf = SourceFile { path: key, display: "<prelude>".into(), src: PRELUDE.into(), ast, package: "std".into() };
    sources::remember(&sf);
    sf
}

static TRIM_STD: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Load only the standard modules a program names (`mimic check`, `build`,
/// `run`, `test`). Off for the tools that show what the standard library
/// has (the language server, `mimic doc`): they load all of it.
pub fn trim_std(on: bool) {
    TRIM_STD.store(on, std::sync::atomic::Ordering::Relaxed);
}

fn trimming_std() -> bool {
    TRIM_STD.load(std::sync::atomic::Ordering::Relaxed)
        && !std::env::var("MIMIC_STD_TRIM").is_ok_and(|v| v == "0")
        && std::env::var_os("MIMIC_CHECK_STD").is_none()
}

/// Standard modules the compiler itself writes calls to, whatever the
/// program names: bit patterns become `math::to_bits`, `bytes::from`
/// (crates/mimic-syntax/src/bits.rs). A test (below) finds every such
/// `"<module>::` in the compiler's sources and fails when one is missing.
const STD_ALWAYS: &[&str] = &["math", "bytes"];

/// The prelude with only the standard modules `files` use: a module is kept
/// when its name is a word of a program's file (`math` in `math::sqrt`, in
/// `use math`, even in a comment: a word too many only keeps a module), or
/// of a module kept, or is in [`STD_ALWAYS`]. The prelude's own items (the
/// names visible everywhere) are always all there. Only the parts kept are
/// read from the cache.
fn trimmed_prelude(files: &[SourceFile]) -> SourceFile {
    let parts = std_parts();
    let mut keep: HashSet<&str> = STD_ALWAYS.iter().copied().collect();
    let mut modules: HashMap<&str, &[String]> = HashMap::new();
    for p in &parts.parts {
        match &p.module {
            Some(m) => {
                modules.insert(m.as_str(), &p.names);
            }
            None => keep.extend(p.names.iter().map(String::as_str)),
        }
    }
    for f in files {
        let mut words = Vec::new();
        use_words(&f.ast.module.items, &mut words);
        program_words(&f.src, |w| words.push(w));
        for w in words {
            if let Some((name, _)) = modules.get_key_value(w) {
                keep.insert(name);
            }
        }
    }
    // (what the modules kept name, until nothing more is added)
    let mut todo: Vec<&str> = keep.iter().copied().collect();
    while let Some(m) = todo.pop() {
        for n in modules.get(m).copied().unwrap_or_default() {
            if keep.insert(n.as_str()) {
                todo.push(n.as_str());
            }
        }
    }
    let kept = modules.keys().filter(|m| keep.contains(*m)).count();
    mimic_syntax::timings::note("standard modules", format!("{kept} of {}", modules.len()));
    // (a part that does not read back: the whole prelude, parsed)
    let ast = parts.file(|m| keep.contains(m)).unwrap_or_else(|| parse_file(PRELUDE).expect("the prelude parses"));
    SourceFile { path: PathBuf::from("<prelude>"), display: "<prelude>".into(), src: PRELUDE.into(), ast, package: "std".into() }
}

/// The prelude's parse in parts, as the cache keeps it: each run of the
/// prelude's own items, and each standard module (its top-level modules)
/// on its own, so a build reads only the modules it uses.
struct StdParts {
    bytes: Vec<u8>,
    parts: Vec<StdPart>,
    /// every standard function, in the order the whole library registers
    /// them: what mod.mim lists and `mimic check` counts, the same whether
    /// a program loads all of the library or part
    rows: Vec<StdRow>,
}

/// A standard function as mod.mim shows it.
pub struct StdRow {
    pub path: String,
    pub is_extern: bool,
    pub is_pub: bool,
    pub line: i64,
    /// its signature in words (`Function::signature`)
    pub sig: String,
}

struct StdPart {
    /// `None`: items of the prelude's own (always read)
    module: Option<String>,
    /// the standard modules its text names (words of it, as
    /// [`trimmed_prelude`] reads a program's)
    names: Vec<String>,
    /// its parse: `store::encode` of the prelude holding these items only
    at: std::ops::Range<usize>,
    /// a module's types alone (its nested modules' too), read when the
    /// module is left out: the runtime knows the standard types by name
    /// (`mim_desc_chan_Sender`), so every one of them is in every program
    shell: std::ops::Range<usize>,
}

const STD_PARTS_MAGIC: &[u8] = b"mimic-std-parts\0";

impl StdParts {
    /// Parts of the prelude's parse, and what each names.
    fn make(ast: &mimic_syntax::ast::File) -> StdParts {
        use mimic_syntax::ast::{File, Item, ModuleDecl};
        let names: HashSet<&str> = ast.module.items.iter().filter_map(|it| if let Item::Module(m) = it { Some(m.name.as_str()) } else { None }).collect();
        let words_in = |text: &str, own: &str, out: &mut Vec<String>| {
            module_words(text, true, |w| {
                if w != own && names.contains(w) && !out.iter().any(|o| o == w) {
                    out.push(w.to_string());
                }
            });
        };
        let m = &ast.module;
        let holding = |items: Vec<Item>| File { module: ModuleDecl { name: m.name.clone(), is_pub: m.is_pub, items, span: m.span, full: m.full } };
        let mut bytes = Vec::new();
        let mut parts: Vec<StdPart> = Vec::new();
        let mut run: Vec<Item> = Vec::new();
        let mut run_names: Vec<String> = Vec::new();
        fn types_only(m: &ModuleDecl) -> ModuleDecl {
            let items = m
                .items
                .iter()
                .filter_map(|it| match it {
                    Item::Type(_) => Some(it.clone()),
                    Item::Module(inner) => Some(Item::Module(types_only(inner))),
                    _ => None,
                })
                .collect();
            ModuleDecl { name: m.name.clone(), is_pub: m.is_pub, items, span: m.span, full: m.full }
        }
        let put = |module: Option<String>, names: Vec<String>, items: Vec<Item>, bytes: &mut Vec<u8>, parts: &mut Vec<StdPart>| {
            let shell_items: Vec<Item> = items.iter().filter_map(|it| if let Item::Module(m) = it { Some(Item::Module(types_only(m))) } else { None }).collect();
            let start = bytes.len();
            bytes.extend_from_slice(&mimic_syntax::store::encode(&holding(items)));
            let at = start..bytes.len();
            let shell = if module.is_some() {
                let start = bytes.len();
                bytes.extend_from_slice(&mimic_syntax::store::encode(&holding(shell_items)));
                start..bytes.len()
            } else {
                at.end..at.end
            };
            parts.push(StdPart { module, names, at, shell });
        };
        let text = |s: mimic_syntax::Span| PRELUDE.get(s.start..s.end).unwrap_or("");
        let mut at = 0;
        for it in &ast.module.items {
            match it {
                Item::Module(m) => {
                    words_in(PRELUDE.get(at.min(m.full.start)..m.full.start).unwrap_or(""), "", &mut run_names);
                    if !run.is_empty() {
                        put(None, std::mem::take(&mut run_names), std::mem::take(&mut run), &mut bytes, &mut parts);
                    }
                    let mut own = Vec::new();
                    words_in(text(m.full), &m.name, &mut own);
                    let mut used = Vec::new();
                    use_words(&m.items, &mut used);
                    for w in used {
                        if w != m.name && names.contains(w) && !own.iter().any(|o| o == w) {
                            own.push(w.to_string());
                        }
                    }
                    put(Some(m.name.clone()), own, vec![it.clone()], &mut bytes, &mut parts);
                    at = at.max(m.full.end);
                }
                _ => {
                    if let Item::Use(u) = it {
                        for w in &u.path {
                            if names.contains(w.as_str()) && !run_names.contains(w) {
                                run_names.push(w.clone());
                            }
                        }
                    }
                    run.push(it.clone())
                }
            }
        }
        words_in(PRELUDE.get(at..).unwrap_or(""), "", &mut run_names);
        put(None, run_names, run, &mut bytes, &mut parts);
        // (the library on its own registers its functions as it does after
        // a program's: nothing of a program's changes them)
        let sf = SourceFile { path: PathBuf::from("<prelude>"), display: "<prelude>".into(), src: PRELUDE.into(), ast: ast.clone(), package: "std".into() };
        let (lib, _) = Program::build(vec![sf], "std");
        let rows = (0..lib.fns.len())
            .map(|f| {
                let func = &lib.fns[f];
                StdRow {
                    path: lib.fn_path(f).join("::"),
                    is_extern: matches!(func.kind, mimic_check::FnKind::Extern { .. }),
                    is_pub: func.is_pub,
                    line: func.span.line.max(1) as i64,
                    sig: func.signature(),
                }
            })
            .collect();
        StdParts { bytes, parts, rows }
    }

    /// The bytes the cache keeps: the parts' list, then their parses.
    fn encode(&self) -> Vec<u8> {
        let mut w = STD_PARTS_MAGIC.to_vec();
        let num = |w: &mut Vec<u8>, n: usize| w.extend_from_slice(&(n as u64).to_le_bytes());
        let text = |w: &mut Vec<u8>, s: &str| {
            num(w, s.len());
            w.extend_from_slice(s.as_bytes());
        };
        num(&mut w, self.parts.len());
        for p in &self.parts {
            match &p.module {
                Some(m) => text(&mut w, m),
                None => num(&mut w, usize::MAX),
            }
            num(&mut w, p.names.len());
            for n in &p.names {
                text(&mut w, n);
            }
            num(&mut w, p.at.start);
            num(&mut w, p.at.end);
            num(&mut w, p.shell.start);
            num(&mut w, p.shell.end);
        }
        num(&mut w, self.rows.len());
        for r in &self.rows {
            text(&mut w, &r.path);
            num(&mut w, r.is_extern as usize | (r.is_pub as usize) << 1);
            num(&mut w, r.line as usize);
            text(&mut w, &r.sig);
        }
        num(&mut w, self.bytes.len());
        w.extend_from_slice(&self.bytes);
        w
    }

    /// What [`StdParts::encode`] wrote, or `None` when it is not one whole.
    fn decode(b: &[u8]) -> Option<StdParts> {
        let mut pos = STD_PARTS_MAGIC.len();
        if !b.starts_with(STD_PARTS_MAGIC) {
            return None;
        }
        let num = |pos: &mut usize| -> Option<usize> {
            let v = u64::from_le_bytes(b.get(*pos..*pos + 8)?.try_into().ok()?);
            *pos += 8;
            Some(v as usize)
        };
        let text = |pos: &mut usize, n: usize| -> Option<String> {
            let s = std::str::from_utf8(b.get(*pos..pos.checked_add(n)?)?).ok()?.to_string();
            *pos += n;
            Some(s)
        };
        let count = num(&mut pos)?;
        let mut parts = Vec::with_capacity(count.min(1024));
        for _ in 0..count {
            let n = num(&mut pos)?;
            let module = if n == usize::MAX { None } else { Some(text(&mut pos, n)?) };
            let k = num(&mut pos)?;
            let mut names = Vec::with_capacity(k.min(1024));
            for _ in 0..k {
                let n = num(&mut pos)?;
                names.push(text(&mut pos, n)?);
            }
            let (start, end) = (num(&mut pos)?, num(&mut pos)?);
            let (s0, s1) = (num(&mut pos)?, num(&mut pos)?);
            parts.push(StdPart { module, names, at: start..end, shell: s0..s1 });
        }
        let count = num(&mut pos)?;
        let mut rows = Vec::with_capacity(count.min(1 << 16));
        for _ in 0..count {
            let n = num(&mut pos)?;
            let path = text(&mut pos, n)?;
            let flags = num(&mut pos)?;
            let line = num(&mut pos)? as i64;
            let n = num(&mut pos)?;
            let sig = text(&mut pos, n)?;
            rows.push(StdRow { path, is_extern: flags & 1 != 0, is_pub: flags & 2 != 0, line, sig });
        }
        let len = num(&mut pos)?;
        let bytes = b.get(pos..)?.to_vec();
        (bytes.len() == len && parts.iter().all(|p| p.at.start <= p.at.end && p.at.end <= len && p.shell.start <= p.shell.end && p.shell.end <= len)).then_some(StdParts { bytes, parts, rows })
    }

    /// The prelude's parse with the modules `keep` says yes to (its own
    /// items all there, in the order written; of the other modules, their
    /// types), or `None` when a part does not read back.
    fn file(&self, keep: impl Fn(&str) -> bool) -> Option<mimic_syntax::ast::File> {
        let mut out: Option<mimic_syntax::ast::File> = None;
        for p in &self.parts {
            let range = if p.module.as_deref().is_some_and(|m| !keep(m)) { p.shell.clone() } else { p.at.clone() };
            let f = mimic_syntax::store::decode(&self.bytes[range])?;
            match &mut out {
                None => out = Some(f),
                Some(o) => o.module.items.extend(f.module.items),
            }
        }
        out
    }
}

/// The prelude's parse in parts: read from the cache this compiler made at
/// its first build (`MIMIC_PRELUDE_CACHE=0`: parsed every time). It depends
/// on the compiler alone (the prelude is inside it), so it is made once per
/// compiler version; builds running at once each read a whole file or
/// none, as the file is written under another name and renamed into place.
fn std_parts() -> &'static StdParts {
    static PARTS: std::sync::OnceLock<StdParts> = std::sync::OnceLock::new();
    PARTS.get_or_init(read_std_parts)
}

/// Every standard function as mod.mim lists them (see [`StdParts::rows`]).
pub fn std_rows() -> &'static [StdRow] {
    &std_parts().rows
}

/// How many functions `mimic check` reports for `p`: the program's own and
/// the whole standard library's, however much of it was loaded.
pub fn function_count(p: &Program) -> usize {
    p.fns.iter().filter(|f| p.mods[f.module].package != "std").count() + std_rows().len()
}

/// [`std_parts`], read or made (once a process).
fn read_std_parts() -> StdParts {
    let parse = || StdParts::make(&parse_file(PRELUDE).expect("the prelude parses"));
    if std::env::var("MIMIC_PRELUDE_CACHE").is_ok_and(|v| v == "0") {
        return parse();
    }
    let Some(path) = prelude_cache_path() else { return parse() };
    if let Ok(bytes) = fs::read(&path)
        && let Some(parts) = StdParts::decode(&bytes)
    {
        mimic_syntax::timings::note("prelude", "cached");
        return parts;
    }
    mimic_syntax::timings::note("prelude", "parsed");
    let parts = parse();
    let dir = path.parent().unwrap_or(Path::new("."));
    if fs::create_dir_all(dir).is_ok() {
        // the parses of other compilers (older builds of it) go
        if let Ok(entries) = fs::read_dir(dir) {
            for e in entries.flatten() {
                let old = e.metadata().and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok()).is_some_and(|age| age.as_secs() > 86_400);
                if old && e.path() != path {
                    let _ = fs::remove_file(e.path());
                }
            }
        }
        let _ = mimic_toolchain::jobs::write_atomic(&path, &parts.encode());
    }
    parts
}

/// Each word of `text` that may name a module: one followed by `::`
/// (`math::sqrt`, `http::Response`, `super::json::encode`) and every word
/// of a line that starts with `use` (`use math`). Strings are read too, and
/// comments unless `code_only` (the standard library's own text, whose
/// comments name modules in examples): a word too many only keeps a module.
fn module_words<'a>(text: &'a str, code_only: bool, mut f: impl FnMut(&'a str)) {
    let b = text.as_bytes();
    let mut i = 0;
    // (on this line: a `use` begun, the words before it, anything else)
    let (mut use_line, mut words, mut pub_first, mut other) = (false, 0, false, false);
    let mut in_string = false;
    while i < b.len() {
        let c = b[i];
        if c == b'\n' {
            i += 1;
            (use_line, words, pub_first, other) = (false, 0, false, false);
            continue;
        }
        if code_only {
            if in_string && c == b'\\' {
                i += 2;
                continue;
            }
            if c == b'"' {
                in_string = !in_string;
            }
            // (`//` or `⍝`: a comment to the end of the line)
            if !in_string && (b[i..].starts_with(b"//") || b[i..].starts_with("⍝".as_bytes())) {
                while i < b.len() && b[i] != b'\n' {
                    i += 1;
                }
                continue;
            }
        }
        if c.is_ascii_alphabetic() || c == b'_' {
            let s = i;
            while i < b.len() && (b[i].is_ascii_alphanumeric() || b[i] == b'_') {
                i += 1;
            }
            let word = &text[s..i];
            if !other && (words == 0 || (words == 1 && pub_first)) && word == "use" {
                use_line = true;
            }
            pub_first |= words == 0 && word == "pub";
            words += 1;
            if use_line || b[i..].starts_with(b"::") {
                f(word);
            }
        } else {
            other |= !c.is_ascii_whitespace();
            i += 1;
        }
    }
}

/// [`module_words`] of a program's file (comments read too), quicker: the
/// `::` found by a substring search, the lines by their ends, so a large
/// program's text costs little more than reading it.
fn program_words<'a>(text: &'a str, mut f: impl FnMut(&'a str)) {
    let b = text.as_bytes();
    let ident = |c: u8| c.is_ascii_alphanumeric() || c == b'_';
    for (at, _) in text.match_indices("::") {
        let start = b[..at].iter().rposition(|&c| !ident(c)).map_or(0, |p| p + 1);
        if start < at && !b[start].is_ascii_digit() {
            f(&text[start..at]);
        }
    }
    for line in text.lines() {
        let t = line.trim_start();
        let t = t.strip_prefix("pub").filter(|r| r.starts_with(char::is_whitespace)).map_or(t, str::trim_start);
        if t.strip_prefix("use").is_some_and(|r| !r.bytes().next().is_some_and(ident)) {
            module_words(line, false, &mut f);
        }
    }
}

/// The paths of every `use` in `items` (nested modules' too): a `use`
/// written over several lines, which [`module_words`] reads in part.
fn use_words<'a>(items: &'a [mimic_syntax::ast::Item], out: &mut Vec<&'a str>) {
    for it in items {
        match it {
            mimic_syntax::ast::Item::Use(u) => out.extend(u.path.iter().map(String::as_str)),
            mimic_syntax::ast::Item::Module(m) => use_words(&m.items, out),
            _ => {}
        }
    }
}

/// The prelude's parse for this compiler: named by its version, its own
/// executable (a compiler built again is another compiler) and the text.
fn prelude_cache_path() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok().and_then(|e| fs::metadata(e).ok())?;
    let id = format!("{}|{}|{}|{:?}|", env!("CARGO_PKG_VERSION"), env!("MIMIC_COMMIT"), exe.len(), exe.modified().ok());
    let mut bytes = id.into_bytes();
    bytes.extend_from_slice(PRELUDE.as_bytes());
    Some(packages::cache_dir().join("prelude").join(format!("{}.std", mimic_syntax::cache_key(&bytes))))
}

/// Where source text comes from, and parses worth keeping. A command run
/// once reads every file from disk and keeps nothing; a long-running process
/// (the Workbench engine) turns the cache on, so only changed files are
/// parsed again, and gives the text of files open in an editor, which wins
/// over the file on disk.
pub mod sources {
    use mimic_check::SourceFile;
    use std::collections::HashMap;
    use std::path::{Path, PathBuf};
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicBool, Ordering};

    static KEEP: AtomicBool = AtomicBool::new(false);
    static CONTRACTS: AtomicBool = AtomicBool::new(true);

    /// Compile `requires` and `ensures` checks in (debug builds, tests,
    /// checking) or leave them out (release builds).
    pub fn set_contracts(on: bool) {
        CONTRACTS.store(on, Ordering::Relaxed);
    }

    pub fn contracts() -> bool {
        CONTRACTS.load(Ordering::Relaxed)
    }
    static OPEN: Mutex<Option<HashMap<PathBuf, String>>> = Mutex::new(None);
    /// path → (hash of text, package, display, the parse)
    static PARSED: Mutex<Option<HashMap<PathBuf, (u64, SourceFile)>>> = Mutex::new(None);

    /// Keep parsed files for the life of the process.
    pub fn keep_parses() {
        KEEP.store(true, Ordering::Relaxed);
    }

    /// The text of a file open in an editor (`None`: use the file on disk again).
    pub fn set_open(path: &Path, text: Option<String>) {
        let mut open = OPEN.lock().unwrap();
        let open = open.get_or_insert_with(HashMap::new);
        let real = super::canonical(path);
        match text {
            Some(t) => open.insert(real, t),
            None => open.remove(&real),
        };
    }

    /// The text of `path`: the editor's, or the file's.
    pub fn read(path: &Path) -> std::io::Result<String> {
        if let Some(open) = OPEN.lock().unwrap().as_ref()
            && !open.is_empty()
        {
            // the same file may be named two ways (`/var` and `/private/var`)
            let real = super::canonical(path);
            if let Some(t) = open.get(path).or_else(|| open.get(&real)) {
                return Ok(t.clone());
            }
        }
        std::fs::read_to_string(path)
    }

    /// A parse kept from before, if the text is the same.
    pub fn parsed(path: &Path, src: &str, package: &str, display: &str) -> Option<SourceFile> {
        if !KEEP.load(Ordering::Relaxed) {
            return None;
        }
        let hash = mimic_syntax::quick_hash(src.as_bytes());
        let kept = PARSED.lock().unwrap();
        let (h, sf) = kept.as_ref()?.get(path)?;
        // (the parse depends on whether contracts are compiled in)
        (*h == hash ^ contracts() as u64 && sf.package == package && sf.display == display && sf.src == src).then(|| sf.clone())
    }

    /// Keep a fresh parse (before C headers are imported into it).
    pub fn remember(sf: &SourceFile) {
        if KEEP.load(Ordering::Relaxed) {
            let hash = mimic_syntax::quick_hash(sf.src.as_bytes()) ^ contracts() as u64;
            PARSED.lock().unwrap().get_or_insert_with(HashMap::new).insert(sf.path.clone(), (hash, sf.clone()));
        }
    }
}

fn display_path(root: Option<&Path>, p: &Path) -> String {
    root.and_then(|r| p.strip_prefix(r).ok()).unwrap_or(p).display().to_string()
}

fn read_parse(path: &Path, display: String, package: &str, report: &mut Report, tests: bool) -> Option<SourceFile> {
    let src = match sources::read(path) {
        Ok(s) if tests => with_doc_tests(&s),
        Ok(s) => s,
        Err(e) => {
            report.push_plain(&C::IO, format!("cannot read {}: {e}", path.display()));
            return None;
        }
    };
    if let Some(sf) = sources::parsed(path, &src, package, &display) {
        return Some(sf);
    }
    match parse_file(&src).and_then(|mut ast| mimic_syntax::desugar::lift_arms(&mut ast).map(|_| ast)) {
        Ok(mut ast) => {
            mimic_syntax::desugar::contracts(&mut ast, &src, sources::contracts());
            expect_with_text(&mut ast.module.items, &src);
            // (after the `expect` rewrite: a property's body moves out of its test)
            if let Err(d) = mimic_syntax::desugar::properties(&mut ast) {
                report.push_in(Some(path), &display, &src, d);
                return None;
            }
            let sf = SourceFile { path: path.to_path_buf(), display, src, ast, package: package.into() };
            sources::remember(&sf);
            Some(sf)
        }
        Err(d) => {
            report.push_in(Some(path), &display, &src, d);
            None
        }
    }
}

/// Examples in comments, for `mimic test`: a `// > expression` line and the
/// comment line after it, which is what `print` would show for the value.
///
/// ```text
/// // The larger of two numbers.
/// // > larger(3, 7)
/// // 7
/// ```
///
/// Each becomes a test at the end of the file (so line numbers stay), in the
/// file's own module.
pub fn with_doc_tests(src: &str) -> String {
    let lines: Vec<&str> = src.lines().collect();
    let mut tests = String::new();
    for (i, line) in lines.iter().enumerate() {
        // (`⍝`, the comment's glyph, as `//`)
        let comment = |l: &str| l.trim_start().strip_prefix("//").or_else(|| l.trim_start().strip_prefix('⍝')).map(str::to_string);
        let Some(expr) = comment(line).and_then(|c| c.strip_prefix(" > ").map(str::to_string)) else { continue };
        let Some(want) = lines.get(i + 1).and_then(|l| comment(l)) else { continue };
        let want = want.strip_prefix(' ').map(str::to_string).unwrap_or(want);
        if want.starts_with("> ") {
            continue;
        }
        let quoted: String = want
            .chars()
            .flat_map(|c| match c {
                '"' | '\\' | '{' | '}' => vec!['\\', c],
                _ => vec![c],
            })
            .collect();
        tests += &format!("\ntest \"example on line {}\" {{ expect(string({}) == \"{quoted}\") }}\n", i + 1, expr.trim());
    }
    if tests.is_empty() { src.to_string() } else { format!("{src}\n{tests}") }
}

/// In tests (`test "…" { }`, functions named `test …`): `expect(a == b)`
/// becomes `expect_cmp(op, a, b, "a == b", line)` and `expect(c)` becomes
/// `expect_true(c, "c", line)`, so a failure shows what was expected.
fn expect_with_text(items: &mut [mimic_syntax::ast::Item], src: &str) {
    use mimic_syntax::ast::{BinOp, Expr, ExprKind, Item};
    for it in items {
        match it {
            Item::Module(m) => expect_with_text(&mut m.items, src),
            Item::Fn(f) if f.name.starts_with("test ") => {
                f.body.walk_mut(&mut |e: &mut Expr| {
                    let ExprKind::Call { callee, args } = &mut e.kind else { return };
                    if args.len() != 1 || !matches!(&callee.kind, ExprKind::Path(p) if p.len() == 1 && p[0] == "expect") {
                        return;
                    }
                    let arg = args.pop().unwrap();
                    let text = src.get(arg.span.start..arg.span.end).unwrap_or("").trim().to_string();
                    let span = e.span;
                    let lit = |k: ExprKind| Expr { kind: k, span };
                    let line = lit(ExprKind::Int(span.line as i64));
                    let (name, new_args) = match arg.kind {
                        ExprKind::Binary { op: op @ (BinOp::Eq | BinOp::Ne | BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge), lhs, rhs } => {
                            ("expect_cmp", vec![lit(ExprKind::Int(op as i64)), *lhs, *rhs, lit(ExprKind::Str(text)), line])
                        }
                        kind => ("expect_true", vec![Expr { kind, span: arg.span }, lit(ExprKind::Str(text)), line]),
                    };
                    **callee = lit(ExprKind::Path(vec![name.into()]));
                    *args = new_args;
                });
            }
            _ => {}
        }
    }
}

/// Load, parse, resolve and check for the host. Errors come back as a structured report.
pub fn load(input: &Input) -> Result<Program, Report> {
    load_for(input, &Target::host())
}

/// Like [`load`], for a target: C headers (`extern "C" include`) are read as
/// that target sees them.
pub fn load_for(input: &Input, target: &Target) -> Result<Program, Report> {
    load_with(input, target, false)
}

/// `tests`: also src/test.mim (for `mimic test`).
pub fn load_with(input: &Input, target: &Target, tests: bool) -> Result<Program, Report> {
    if !trimming_std() {
        return load_std(input, target, tests, false);
    }
    // (a program with errors is loaded again with every standard module,
    // so its messages are the same as ever: a suggestion may name one the
    // program does not, and a module left out by mistake shows as an error)
    load_std(input, target, tests, true).or_else(|_| {
        mimic_syntax::timings::note("standard modules", "all (the program has errors)");
        load_std(input, target, tests, false)
    })
}

/// [`load_with`]: `trim`, only the standard modules the program names.
fn load_std(input: &Input, target: &Target, tests: bool, trim: bool) -> Result<Program, Report> {
    let mut clock = Phases::new();
    let mut report = Report::default();
    let mut files = Vec::new();
    let pkg = input.name();
    match input {
        Input::File(f) => {
            if let Some(sf) = read_parse(f, f.display().to_string(), &pkg, &mut report, tests) {
                if sf.ast.module.name != "main" {
                    let d = mimic_syntax::Diag::new(
                        &C::ENTRY_MODULE,
                        format!("a file used on its own must declare `module main` (found `module {}`)", sf.ast.module.name),
                        sf.ast.module.span,
                    )
                    .help("a module of a project is checked and built with its project: run `mimic check` or `mimic build` in the project's folder (the one with mim.mim)");
                    report.push_in(Some(&sf.path), &sf.display, &sf.src, d);
                }
                files.push(sf);
            }
        }
        Input::Project(p) => {
            for path in p.sources()? {
                // test.mim is only compiled by `mimic test`
                if !tests && path.file_name().is_some_and(|n| n == "test.mim") && path.parent() == Some(&p.root.join("src")) {
                    continue;
                }
                if let Some(sf) = read_parse(&path, display_path(Some(&p.root), &path), &pkg, &mut report, tests) {
                    files.push(sf);
                }
            }
            if !p.manifest.bin && !files.iter().any(|f| f.ast.module.name == "lib") {
                report.push_plain(&C::ENTRY_MODULE, "library projects need src/lib.mim with `module lib`");
            }
            // dependencies (transitively), compiled from their library sources
            let mut seen = BTreeSet::from([pkg.clone()]);
            let mut queue: Vec<(PathBuf, mimic_project::Dependency)> =
                p.manifest.dependencies.iter().map(|d| (p.root.clone(), d.clone())).collect();
            let dep_err = |s: String| Report::from_text(&C::DEPENDENCY, &s);
            while let Some((from_root, dep)) = queue.pop() {
                if !seen.insert(dep.name.clone()) {
                    continue;
                }
                let holder = Project::load(&from_root)?;
                let dir = holder.dep_dir(&dep).map_err(dep_err)?;
                let dp = Project::load(&dir)?;
                if dp.manifest.name != dep.name {
                    return Err(Report::plain(
                        &C::DEPENDENCY,
                        format!("dependency `{}` resolves to {}, whose mim.mim names it `{}`", dep.name, dir.display(), dp.manifest.name),
                    ));
                }
                if !dp.manifest.lib {
                    return Err(Report::plain(&C::DEPENDENCY, format!("dependency `{}` is not a library", dep.name)));
                }
                for path in dp.sources()? {
                    let fname = path.file_name().unwrap().to_string_lossy().to_string();
                    if path.parent() == Some(&dir.join("src")) && (fname == "main.mim" || fname == "test.mim") {
                        continue;
                    }
                    let shown = format!("{}/{}", dep.name, display_path(Some(&dir), &path));
                    if let Some(sf) = read_parse(&path, shown, &dep.name, &mut report, false) {
                        files.push(sf);
                    }
                }
                for d in &dp.manifest.dependencies {
                    queue.push((dir.clone(), d.clone()));
                }
            }
        }
    }
    clock.mark("read and parse");
    if !report.entries.is_empty() {
        return Err(report);
    }
    // C headers named by `extern "C" include "…"`
    let mut wrappers: Vec<String> = Vec::new();
    for sf in &mut files {
        let dirs = header_dirs(input, Some(&sf.path));
        let mut errs = Vec::new();
        import_headers(&mut sf.ast.module.items, &dirs, target, &mut errs, &mut wrappers);
        for (msg, span) in errs {
            report.push_in(Some(&sf.path), &sf.display, &sf.src, mimic_syntax::Diag::new(&C::CIMPORT, msg, span));
        }
    }
    if !report.entries.is_empty() {
        return Err(report);
    }
    clock.mark("C headers");
    let prelude = if trim { trimmed_prelude(&files) } else { prelude_file() };
    files.push(prelude);
    clock.mark("prelude");
    let (mut program, diags) = Program::build(files, &pkg);
    if let Input::Project(p) = input
        && let Some(m) = &p.entry
    {
        program.entry_module = m.clone();
    }
    clock.mark("resolve");
    if !wrappers.is_empty() {
        // one C file with every struct wrapper, named by its content
        let text = wrappers.join("\n");
        let dir = packages::cache_dir().join("cimport");
        let path = dir.join(format!("wrap-{}.c", mimic_syntax::cache_key(text.as_bytes())));
        if !path.is_file() {
            let _ = fs::create_dir_all(&dir);
            mimic_toolchain::jobs::write_atomic(&path, text.as_bytes()).map_err(|e| Report::plain(&C::CIMPORT, e))?;
        }
        program.c_sources.push(path);
    }
    if !diags.is_empty() {
        return Err(Report::from_program(&program, diags));
    }
    // named and default arguments become plain positional calls
    let ndiags = mimic_check::normalize(&mut program);
    clock.mark("normalize");
    if !ndiags.is_empty() {
        return Err(Report::from_program(&program, ndiags));
    }
    let diags = mimic_check::check(&program, &Options { require_main: input.is_bin() && !tests, check_std: std::env::var_os("MIMIC_CHECK_STD").is_some() });
    clock.mark("check");
    if !diags.is_empty() {
        return Err(Report::from_program(&program, diags));
    }
    // static type errors (inference over every reachable specialisation)
    let mut tinfo = mimic_check::types::infer(&program, &mimic_check::types::default_roots(&program, !input.is_bin()));
    clock.mark("types");
    if !tinfo.errors.is_empty() {
        return Err(Report::from_program(&program, tinfo.errors));
    }
    // warnings: the program compiles (a matrix where a list is declared)
    if !tinfo.warnings.is_empty() {
        eprint!("{}", Report::from_program(&program, std::mem::take(&mut tinfo.warnings)).human());
    }
    // the array core's glyphs (`⍋`, `∊`, `xs[is] = vs`, …) as the calls
    // their types choose
    mimic_check::glyphs::lower(&mut program, &tinfo);
    // (the types, freed on another thread: the program goes on meanwhile)
    mimic_syntax::par::free_later(tinfo);
    clock.mark("lower glyphs");
    Ok(program)
}

/// Where each piece of the program runs, as a release build for this
/// machine decides it (`mimic why`, the labels in editors).
pub fn plan(input: &Input, program: &Program) -> Result<Vec<mimic_codegen::Decision>, String> {
    let profile = Profile::for_input(input, true);
    let is_exe = input.is_bin();
    mimic_codegen::plan(
        program,
        &mimic_codegen::Settings {
            triple: None,
            native: true,
            opt_level: profile.opt,
            leak_check: false,
            memcheck: !profile.release,
            emit_main: is_exe,
            export_pub: !is_exe,
            use_net: profile.net,
            cpu: None,
            features: None,
            abi: None,
            strict_math: profile.strict_math,
            fast_math: profile.fast_math,
            debug_info: false,
            frame_pointers: false,
            coverage: false,
            tests: false,
            split: None,
            object_cache: None,
            tune: None,
            runtime_bc: None,
            size: false,
            pgo: None,
        },
    )
}

/// `MIMIC_DEBUG_PHASES=1`, `--timings`: how long each step of loading a program takes.
struct Phases {
    on: bool,
    last: std::time::Instant,
}

impl Phases {
    fn new() -> Self {
        Phases { on: std::env::var_os("MIMIC_DEBUG_PHASES").is_some() || mimic_syntax::timings::on(), last: std::time::Instant::now() }
    }

    fn mark(&mut self, what: &'static str) {
        if self.on {
            let now = std::time::Instant::now();
            let ms = (now - self.last).as_secs_f64() * 1e3;
            if std::env::var_os("MIMIC_DEBUG_PHASES").is_some() {
                eprintln!("mimic: {what:<16} {ms:>8.2} ms");
            }
            mimic_syntax::timings::record(what, 0, ms);
            self.last = now;
        }
    }
}

// ---- toolchain --------------------------------------------------------------

pub use crate::toolchain::run_tool;
use crate::toolchain::{self, LinkJob, Toolchain};

/// Whether `MIMIC_COUNT_RC=1` asks for a build that counts reference-count
/// operations (the runtime counts them; the code calls it for every one).
pub fn counting_rc() -> bool {
    std::env::var("MIMIC_COUNT_RC").is_ok_and(|v| v == "1")
}

/// Compile (and cache) the C runtime for a target.
pub fn runtime_object(tc: &Toolchain, target: &Target, release: bool, cpu: Option<&str>, frame_pointers: bool) -> Result<PathBuf, String> {
    runtime_build(tc, target, release, cpu, frame_pointers, false)
}

/// Whether a release build links the runtime's LLVM bitcode into the
/// program's module, optimised with it (rtlink.rs in the code generator):
/// `MIMIC_RT_BITCODE=0` links the runtime's object file afterwards instead,
/// as before 0.4.9. Debug builds and `mimic run` (which builds for debug)
/// always link the object file: they are built for speed of building.
pub fn runtime_bitcode_on() -> bool {
    !std::env::var("MIMIC_RT_BITCODE").is_ok_and(|v| v == "0")
}

/// Compile (and cache) the C runtime for a target, as an object file or
/// (`bitcode`) as LLVM bitcode to link into the program's module.
fn runtime_build(tc: &Toolchain, target: &Target, release: bool, cpu: Option<&str>, frame_pointers: bool, bitcode: bool) -> Result<PathBuf, String> {
    // (a native release build's bitcode: made for a CPU level, rtpack.rs)
    let level = if bitcode && release && target.name.is_none() && matches!(cpu, None | Some("native")) { crate::rtpack::cpu_level() } else { None };
    runtime_compile(tc, target, release, cpu, frame_pointers, bitcode, level, true).map(|(p, _)| p)
}

/// `mimic runtime-archive <file>`: the runtime archive of this system
/// (rtpack.rs), made by this compiler.
pub fn runtime_archive(out: &Path) -> Result<(), String> {
    let target = Target::host();
    let mut tc = toolchain::select(&target)?;
    // macOS: made for the oldest system this mimic runs on, so it links into
    // programs made for any later one without a warning
    if let Toolchain::Embedded(toolchain::Sysroot::Darwin { min_os, .. }) = &mut tc {
        *min_os = "11.0".into();
    }
    crate::rtpack::write(out, |level| runtime_for_archive(&tc, &target, level))
}

/// The runtime compiled for `mimic runtime-archive`: the debug object
/// (`level` None) or the release bitcode for a CPU level, never taken from
/// an archive; with its name in the archive.
fn runtime_for_archive(tc: &Toolchain, target: &Target, level: Option<&str>) -> Result<(PathBuf, String), String> {
    let (path, name) = runtime_compile(tc, target, level.is_some(), None, false, level.is_some(), level, false)?;
    Ok((path, name.ok_or("this runtime is not one the archive holds")?))
}

/// Compile (and cache) the runtime. `level`: the CPU level a native build's
/// runtime is made for instead of this machine's CPU. `archive`: a variant
/// the runtime archive holds is taken from it (rtpack.rs) rather than
/// compiled. Also says the variant's name in the archive, when it is one.
#[allow(clippy::too_many_arguments)]
fn runtime_compile(tc: &Toolchain, target: &Target, release: bool, cpu: Option<&str>, frame_pointers: bool, bitcode: bool, level: Option<&str>, archive: bool) -> Result<(PathBuf, Option<String>), String> {
    let portable = cpu == Some("portable");
    let resolved = if portable { portable_cpu(target) } else { cpu.map(String::from) };
    let cpu = resolved.as_deref().or(if portable { Some("") } else { None });
    // the compiler flags (target, sysroot, minimum OS, CPU) are part of the key
    let mut flags: Vec<String> = vec!["-c".into(), if release { "-O3" } else { "-O1" }.into(), "-fPIC".into()];
    if frame_pointers {
        flags.push("-fno-omit-frame-pointer".into());
        // the sampling profiler (MIMIC_PROFILE) is in this runtime alone,
        // the one `mimic profile` builds with: no other executable carries it
        flags.push("-DMIM_PROFILER=1".into());
    }
    // every function of the runtime at a 64-byte boundary: a change to one
    // then moves the functions after it by whole cache lines, never within
    // one, so a benchmark's speed does not change with where its runtime
    // code happens to fall (unchanged programs measured 5-20% slower on one
    // machine after runtime changes they never ran: fib, vm, qoi)
    if !target.name().starts_with("wasm") {
        flags.push("-falign-functions=64".into());
    }
    if bitcode {
        // (optimised whole first, as the object file is, so each runtime
        // function is the one the object file has, its cold paths still
        // out of line: the program's passes then only add what calls from
        // the program make possible)
        flags.push("-emit-llvm".into());
    }
    if !target.is_apple() {
        // a section per function, so the linker drops what a program does not
        // use (Mach-O linkers do this by symbol without being asked)
        flags.extend(["-ffunction-sections".into(), "-fdata-sections".into()]);
    }
    match cpu {
        Some("native") | None if release && target.name.is_none() => {
            // native builds use every feature of this CPU (x86 names it with
            // -march), or of the level chosen for it
            let x86 = cfg!(target_arch = "x86_64");
            flags.push(match level {
                Some(l) => format!("{}={l}", if x86 { "-march" } else { "-mcpu" }),
                None => if x86 { "-march=native" } else { "-mcpu=native" }.into(),
            });
        }
        Some("") => {} // portable without a family baseline: the target default
        Some(cpu) if cpu != "native" => {
            // x86 names a CPU with -march; every other architecture with -mcpu
            let x86 = matches!(target.arch.as_str(), "x86_64" | "x86" | "i386" | "i686");
            flags.push(if x86 { format!("-march={cpu}") } else { format!("-mcpu={cpu}") });
        }
        _ => {}
    }
    // debug builds: the memory check (a freed value marked, and a use of it
    // stops the program; mimic_own.c); release builds compile none of it
    if !release {
        flags.push("-DMIM_MEMCHECK=1".into());
    }
    // MIMIC_COUNT_RC=1: a runtime that counts its reference-count operations
    // (docs/design/ownership.md)
    if counting_rc() {
        flags.push("-DMIM_COUNT_RC=1".into());
    }
    // static Linux: TLS from the bundled Mbed TLS (OpenSSL cannot be loaded)
    let tls = toolchain::static_tls(tc).map(|tls| {
        flags.push("-DMIM_MBEDTLS=1".into());
        flags.extend(tls.cflags);
    });
    // what the runtime archive holds: this system's debug object, and its
    // release bitcode for each CPU level
    let tls = tls.is_some();
    // (a glibc system's archive never serves the bundled musl its host
    // target is on a machine without C tools: targets.rs)
    let plain = target.name.is_none() && !crate::targets::bundled_libc_host() && !frame_pointers && !counting_rc() && !tls;
    let shipped = match (release, bitcode, level) {
        (false, false, None) if plain && cpu.is_none() => Some("debug.o".to_string()),
        (true, true, Some(l)) if plain => Some(format!("release-{l}.bc")),
        _ => None,
    };
    let base_args = toolchain::cc_key_args(tc, target);
    // (the sources' own hash made when the compiler was built: build.rs);
    // BLAKE3, as a runtime made on one machine may one day serve another
    let key = blake3_key(format!("{}{}{base_args:?}{flags:?}", env!("MIMIC_RUNTIME_HASH"), target.name()).as_bytes());
    let dir = packages::cache_dir().join("runtime");
    fs::create_dir_all(&dir).map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
    let obj = dir.join(format!("mimic_rt-{}-{key}.{}", target.name(), if bitcode { "bc" } else { "o" }));
    if obj.is_file() {
        mimic_syntax::timings::note("runtime", "cached");
        return Ok((obj, shipped));
    }
    if archive && shipped.as_deref().is_some_and(|n| crate::rtpack::take(n, &obj)) {
        mimic_syntax::timings::note("runtime", "prebuilt");
        return Ok((obj, shipped));
    }
    mimic_syntax::timings::note("runtime", "compiled");
    // each runtime version gets its own directory: mimic_rt.c #includes mimic_net.c
    let src_dir = runtime_sources(&dir, &key)?;
    let src = src_dir.join("mimic_rt.c");
    let tmp = mimic_toolchain::jobs::temp_beside(&obj);
    let mut c = toolchain::cc(tc, target);
    c.args(&flags).arg(&src).arg("-o").arg(&tmp);
    run_tool(c, "compiling the mimic runtime").map_err(|e| match tc {
        // (a Mac without the SDK builds with the prebuilt runtime only)
        Toolchain::Embedded(toolchain::Sysroot::Darwin { sdk, .. }) if !toolchain::has_sdk(sdk) => format!(
            "{e}\nnote: this build compiles the runtime from source (not one of the prebuilt ones in {}), which needs the macOS SDK: install the Command Line Tools with `xcode-select --install`",
            crate::rtpack::FILE
        ),
        _ => e,
    })?;
    fs::rename(&tmp, &obj).map_err(|e| e.to_string())?;
    Ok((obj, shipped))
}

/// The runtime's sources for one version, written once. A finished
/// directory is never written again: replacing a file other builds are
/// compiling from frees its inode, the next file written can get the same
/// number, and the C compiler, which knows files by inode, then takes one
/// file for another (`redefinition of 'MIM_UI_JS'`: mimic_json.c read as
/// mimic_ui.c). So the files go into a private directory, which is moved
/// into place whole; a build that finds the shared one complete uses it,
/// and one that cannot move its own there (another build was first, or the
/// shared one lost files to a cleaner) compiles from its own.
fn runtime_sources(dir: &Path, key: &str) -> Result<PathBuf, String> {
    const MARKER: &str = ".complete";
    let shared = dir.join(format!("sources-{key}"));
    if mimic_toolchain::jobs::intact(&shared, MARKER) {
        return Ok(shared);
    }
    let own = mimic_toolchain::jobs::temp_beside(&shared);
    fs::create_dir_all(&own).map_err(|e| format!("cannot create {}: {e}", own.display()))?;
    for (name, text) in [
        ("mimic_rt.c", RUNTIME_C),
        ("mimic_net.c", RUNTIME_NET_C),
        ("mimic_std.c", RUNTIME_STD_C),
        ("mimic_sched.c", RUNTIME_SCHED_C),
        ("mimic_io.c", RUNTIME_IO_C),
        ("mimic_ui.c", RUNTIME_UI_C),
        ("mimic_socket.c", RUNTIME_SOCKET_C),
        ("mimic_json.c", RUNTIME_JSON_C),
        ("mimic_window.c", RUNTIME_WINDOW_C),
        ("mimic_gpu.c", RUNTIME_GPU_C),
        ("mimic_own.c", RUNTIME_OWN_C),
        ("mimic_cplx.c", RUNTIME_CPLX_C),
        ("mimic_deflate.c", RUNTIME_DEFLATE_C),
        ("wepoll.c", RUNTIME_WEPOLL_C),
        ("mimic_rt.h", RUNTIME_H),
    ] {
        let path = own.join(name);
        fs::write(&path, text).map_err(|e| format!("cannot write {}: {e}", path.display()))?;
    }
    mimic_toolchain::jobs::seal(&own, MARKER)?;
    if fs::rename(&own, &shared).is_ok() {
        return Ok(shared);
    }
    if mimic_toolchain::jobs::intact(&shared, MARKER) {
        let _ = fs::remove_dir_all(&own);
        return Ok(shared);
    }
    Ok(own)
}

pub struct Artifact {
    pub path: PathBuf,
    pub kind: ArtifactKind,
    /// Why only an object was produced, when that happens.
    pub note: Option<String>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ArtifactKind {
    Executable,
    StaticLibrary,
    /// A `.dll`, `.so` or `.dylib` exporting the `extern "C" fn`s (`--shared`).
    SharedLibrary,
    /// LLVM can generate code for the target, but `mimic` has no C library
    /// for it yet: the program's object file, without the runtime.
    Object,
    /// Like `Object`, for backends that only emit assembly (NVPTX: `.ptx`).
    Assembly,
}

impl ArtifactKind {
    pub fn describe(self) -> &'static str {
        match self {
            ArtifactKind::Executable => "executable",
            ArtifactKind::StaticLibrary => "static library",
            ArtifactKind::SharedLibrary => "shared library",
            ArtifactKind::Object => "object file",
            ArtifactKind::Assembly => "assembly",
        }
    }
    pub fn json(self) -> &'static str {
        match self {
            ArtifactKind::Executable => "executable",
            ArtifactKind::StaticLibrary => "static-library",
            ArtifactKind::SharedLibrary => "shared-library",
            ArtifactKind::Object => "object",
            ArtifactKind::Assembly => "assembly",
        }
    }
}

/// The real path of a file, as tools compare and show it: links resolved,
/// and on Windows without the `\\?\` prefix that `canonicalize` adds
/// (editors and `file:` URIs never use it).
pub fn canonical(p: &Path) -> PathBuf {
    let c = p.canonicalize().unwrap_or_else(|_| p.to_path_buf());
    if cfg!(windows)
        && let Some(s) = c.to_str()
        && let Some(rest) = s.strip_prefix(r"\\?\")
        && !rest.starts_with("UNC\\")
    {
        return PathBuf::from(rest);
    }
    c
}

pub fn out_dir(input: &Input, profile: &Profile, target: &Target) -> PathBuf {
    let base = match input {
        Input::Project(p) => p.target_dir(),
        Input::File(f) => {
            let abs = fs::canonicalize(f).unwrap_or_else(|_| f.clone());
            let h = mimic_syntax::fnv1a(abs.to_string_lossy().as_bytes());
            packages::cache_dir().join("run").join(format!("{}-{h:08x}", input.name()))
        }
    };
    let mut d = base.join(profile.name());
    if target.name.is_some() {
        d = d.join(target.name());
    }
    d
}

/// What generated callback trampolines need from Mimic's runtime.
const CALLBACK_PRELUDE: &str = "typedef struct mim_val mim_val;\n\
mim_val *mim_call(mim_val *f, int f_argc, mim_val **args);\n\
mim_val *mim_int(long long x);\nmim_val *mim_float(double x);\nmim_val *mim_bool(long long x);\n\
mim_val *mim_from_cstr(const char *s);\nlong long mim_as_i64(mim_val *v);\ndouble mim_as_f64(mim_val *v);\n\
void mim_release(mim_val *v);\n";

/// Where C headers are looked for: next to `file`, the project root, `ffi.include`.
fn header_dirs(input: &Input, file: Option<&Path>) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Some(f) = file {
        dirs.push(f.parent().filter(|d| !d.as_os_str().is_empty()).map(Path::to_path_buf).unwrap_or_else(|| PathBuf::from(".")));
    }
    if let Input::Project(p) = input {
        dirs.push(p.root.clone());
        dirs.extend(p.manifest.ffi_include.iter().map(|d| p.root.join(d)));
    }
    dirs
}

/// Fill `extern "C" include` blocks (in every module, nested ones too) with the
/// functions the header makes visible, and put everything that comes from C
/// in its own namespace: each module's `extern "C"` blocks (imported and
/// hand-written functions alike), the records of C structs and their
/// wrappers move into a nested module `c` (or the block's `as` name), so C
/// names are always written `c::printf`, `c::Vec2`, and never collide with
/// Mimic's own. Functions taking or returning structs by value get generated
/// Mimic wrappers and C wrappers (collected in `wrappers`); they are only
/// generated for `trusted` imports, since the wrapper hides the C call.
/// The C header of a hand-written block's structs and of its functions that
/// use them (taken out of the block: the header's import gives them back,
/// taking records); its path, written in the cache.
fn hand_header(b: &mut mimic_syntax::ast::ExternBlock) -> Result<String, (String, mimic_syntax::Span)> {
    use mimic_syntax::ast::Type;
    let names: std::collections::HashSet<String> = b.structs.iter().map(|s| s.name.clone()).collect();
    fn ct(t: &Type, names: &std::collections::HashSet<String>) -> Option<String> {
        Some(match t {
            Type::Named(n, _) => match n.as_str() {
                "i8" => "int8_t".into(),
                "u8" => "uint8_t".into(),
                "i16" => "int16_t".into(),
                "u16" => "uint16_t".into(),
                "i32" => "int32_t".into(),
                "u32" => "uint32_t".into(),
                "i64" => "int64_t".into(),
                "u64" => "uint64_t".into(),
                "isize" => "intptr_t".into(),
                "usize" => "size_t".into(),
                "f32" => "float".into(),
                "f64" => "double".into(),
                "bool" => "_Bool".into(),
                "c_char" => "char".into(),
                "cstr" => "const char *".into(),
                "cptr" => "void *".into(),
                s if names.contains(s) => format!("struct {s}"),
                _ => return None,
            },
            Type::Ptr(inner, _) => format!("{} *", ct(inner, names)?),
            _ => return None,
        })
    }
    let mentions = |t: &Type| t.to_string().split(|c: char| !(c.is_alphanumeric() || c == '_')).any(|w| names.contains(w));
    let mut h = String::from("/* generated by mimic from a hand-written extern block */\n#include <stdint.h>\n#include <stddef.h>\n");
    for s in &b.structs {
        h += &format!("struct {} {{ ", s.name);
        for (f, t) in &s.fields {
            let c = ct(t, &names).ok_or_else(|| (format!("field `{f}` of the C struct `{}` needs a C type (i8 … u64, f32, f64, bool, c_char, cstr, cptr, ptr[T] or a struct of this block), not `{t}`", s.name), s.span))?;
            h += &format!("{c} {f}; ");
        }
        h += "};\n";
    }
    let (uses, rest): (Vec<_>, Vec<_>) = std::mem::take(&mut b.fns).into_iter().partition(|f| f.params.iter().any(|(_, t)| mentions(t)) || f.ret.as_ref().is_some_and(mentions));
    b.fns = rest;
    for f in &uses {
        let bad = |what: &str| (format!("`{}`: {what} needs a C type", f.name), f.span);
        let ret = match &f.ret {
            Some(t) => ct(t, &names).ok_or_else(|| bad("its result"))?,
            None => "void".into(),
        };
        let mut ps = Vec::new();
        for (p, t) in &f.params {
            ps.push(format!("{} {p}", ct(t, &names).ok_or_else(|| bad(&format!("parameter `{p}`")))?));
        }
        if f.variadic {
            ps.push("...".into());
        }
        if ps.is_empty() {
            ps.push("void".into());
        }
        h += &format!("{ret} {}({});\n", f.name, ps.join(", "));
    }
    let dir = mimic_project::packages::cache_dir().join("cimport").join("hand");
    std::fs::create_dir_all(&dir).map_err(|e| (e.to_string(), b.span))?;
    let path = dir.join(format!("hand-{}.h", mimic_syntax::cache_key(h.as_bytes())));
    if !path.is_file() {
        std::fs::write(&path, &h).map_err(|e| (e.to_string(), b.span))?;
    }
    Ok(path.to_string_lossy().into_owned())
}

fn import_headers(
    items: &mut Vec<mimic_syntax::ast::Item>,
    dirs: &[PathBuf],
    target: &Target,
    errs: &mut Vec<(String, mimic_syntax::Span)>,
    wrappers: &mut Vec<String>,
) {
    use mimic_syntax::ast::{Item, ModuleDecl};
    use std::collections::{BTreeMap, HashSet};
    // a scope with no `extern "C"` block and no `extern … include` has
    // nothing to do here (most: no walk of its functions); the modules in
    // it may
    if !items.iter().any(|i| matches!(i, Item::Extern(b) if b.abi == "C" || !b.includes.is_empty())) {
        for item in items.iter_mut() {
            if let Item::Module(m) = item {
                import_headers(&mut m.items, dirs, target, errs, wrappers);
            }
        }
        return;
    }
    let ns_of = |b: &mimic_syntax::ast::ExternBlock| b.alias.clone().unwrap_or_else(|| "c".to_string());
    // C structs written in a hand-written block (`struct pollfd { … }`): a
    // header of the block's own declarations (the structs and the functions
    // that use them), imported as a trusted header is, so the structs are
    // records and those functions take them; only what the block declares
    // (a user could not declare `struct pollfd` without trusting all of
    // poll.h, which the audit warns about)
    let mut hand_headers: HashSet<String> = HashSet::new();
    for item in items.iter_mut() {
        let Item::Extern(b) = item else { continue };
        if b.abi != "C" || b.structs.is_empty() {
            continue;
        }
        match hand_header(b) {
            Ok(path) => {
                hand_headers.insert(path.clone());
                b.includes.push((path, b.span));
            }
            Err((m, sp)) => errs.push((m, sp)),
        }
    }
    // per namespace: the names it has (hand-written declarations win over
    // imported ones; each name is imported once) and its generated Mimic code
    let mut taken: BTreeMap<String, HashSet<String>> = BTreeMap::new();
    let mut generated: BTreeMap<String, String> = BTreeMap::new();
    // per namespace: C constants (`c::SEEK_SET` becomes its value) and
    // getters of globals and expression macros (`c::errno` becomes a call)
    let mut constants: BTreeMap<String, std::collections::HashMap<String, crate::cimport::CConst>> = BTreeMap::new();
    let mut getters: BTreeMap<String, HashSet<String>> = BTreeMap::new();
    // their C, emitted only for the ones the program uses (a getter may name
    // a function of a library the program does not link)
    let mut getter_c: std::collections::HashMap<String, (String, String)> = std::collections::HashMap::new();
    // per namespace: C record → its fields' zero values (`c::T { … }` fills the rest)
    let mut zeros: BTreeMap<String, std::collections::HashMap<String, Vec<(String, String)>>> = BTreeMap::new();
    for item in items.iter() {
        if let Item::Extern(b) = item
            && b.abi == "C"
        {
            taken.entry(ns_of(b)).or_default().extend(b.fns.iter().map(|f| f.name.clone()));
        }
    }
    // the C names this scope's code mentions (`c::name`): only their C
    // wrappers are generated, since a wrapper refers to its C function, and a
    // header can declare functions of libraries the program does not link
    let mut referenced: HashSet<(String, String)> = HashSet::new();
    // names used without a namespace (a C constant written `SEEK_END` gets a
    // declaration below, only so the checker can say to write `c::SEEK_END`)
    let mut bare: HashSet<String> = HashSet::new();
    for item in items.iter() {
        if let Item::Fn(f) = item {
            f.body.walk(&mut |e| match &e.kind {
                mimic_syntax::ast::ExprKind::Path(p) | mimic_syntax::ast::ExprKind::Record { path: p, .. } if p.len() == 2 => {
                    referenced.insert((p[0].clone(), p[1].clone()));
                }
                mimic_syntax::ast::ExprKind::Path(p) if p.len() == 1 => {
                    bare.insert(p[0].clone());
                }
                _ => {}
            });
        }
    }
    for item in items.iter_mut() {
        match item {
            Item::Module(m) => import_headers(&mut m.items, dirs, target, errs, wrappers),
            Item::Extern(b) if !b.includes.is_empty() => {
                let ns = ns_of(b);
                let taken = taken.entry(ns.clone()).or_default();
                for (header, span) in b.includes.clone() {
                    match crate::cimport::import(&header, dirs, target) {
                        Ok(imp) => {
                            // trusted: a function that takes plain structs by
                            // pointer is the record-taking wrapper, not the
                            // opaque-pointer extern
                            let wrapped: HashSet<&str> = if b.trusted || hand_headers.contains(&header) { imp.struct_fns.iter().map(|f| f.name.as_str()).collect() } else { HashSet::new() };
                            for f in imp.extern_fns(true, b.effect, span) {
                                if wrapped.contains(f.name.as_str()) && referenced.contains(&(ns.clone(), f.name.clone())) {
                                    continue;
                                }
                                if taken.insert(f.name.clone()) {
                                    b.fns.push(f);
                                }
                            }
                            zeros.entry(ns.clone()).or_default().extend(imp.zeros.iter().map(|(k, v)| (k.clone(), v.clone())));
                            // the C records the code names (`c::Termios { … }`), with the
                            // records nested in them
                            {
                                let by_name: std::collections::HashMap<String, &String> =
                                    imp.records.values().map(|d| (d.split_whitespace().nth(2).unwrap_or("").to_string(), d)).collect();
                                let mut want: Vec<String> =
                                    referenced.iter().filter(|(n, t)| n == &ns && by_name.contains_key(t)).map(|(_, t)| t.clone()).collect();
                                while let Some(t) = want.pop() {
                                    if !taken.insert(t.clone()) {
                                        continue;
                                    }
                                    let decl = by_name[&t];
                                    generated.entry(ns.clone()).or_default().push_str(&format!("{}\n", decl.replacen("PUB ", "pub ", 1)));
                                    for word in decl.split(|c: char| !(c.is_alphanumeric() || c == '_')) {
                                        if word != t && by_name.contains_key(word) {
                                            want.push(word.to_string());
                                        }
                                    }
                                }
                            }
                            let consts = constants.entry(ns.clone()).or_default();
                            for (name, value) in &imp.constants {
                                if !taken.contains(name) {
                                    consts.entry(name.clone()).or_insert_with(|| value.clone());
                                }
                            }
                            getters.entry(ns.clone()).or_default().extend(imp.globals.iter().cloned());
                            for l in imp.globals_c.lines() {
                                if let Some(sym) = l.split('(').next().and_then(|x| x.rsplit(' ').next()) {
                                    getter_c.entry(sym.to_string()).or_insert_with(|| (imp.include_line.clone(), l.to_string()));
                                }
                            }
                            // callback trampolines (the externs keep their unsafe
                            // rule), for the functions used
                            let used_callbacks: String = imp
                                .callback_c
                                .split("/* mimic:fn ")
                                .filter(|chunk| chunk.split(" */").next().is_some_and(|n| referenced.contains(&(ns.clone(), n.to_string()))))
                                .map(|chunk| chunk.split_once(" */\n").map(|x| x.1).unwrap_or(""))
                                .collect();
                            if !used_callbacks.is_empty() {
                                wrappers.push(format!("{}\n{CALLBACK_PRELUDE}{used_callbacks}", imp.include_line));
                            }
                            if !b.trusted && !hand_headers.contains(&header) {
                                continue; // struct wrappers hide the unsafe call: trusted imports only (and the block's own structs)
                            }
                            let generated = generated.entry(ns.clone()).or_default();
                            let mut c = String::new();
                            for f in &imp.struct_fns {
                                if !referenced.contains(&(ns.clone(), f.name.clone())) {
                                    continue; // not used here
                                }
                                // a wrapper that does not parse is left out, not the header
                                let alone: String = f.uses.iter().map(|r| format!("{}\n", imp.records[r])).collect::<String>() + &f.mimic;
                                if mimic_syntax::parser::parse_file(&format!("module generated\n{}", alone.replace("PUB ", ""))).is_err() {
                                    continue;
                                }
                                if !taken.insert(f.name.clone()) {
                                    continue;
                                }
                                for r in &f.uses {
                                    let decl = &imp.records[r];
                                    let tname = decl.split_whitespace().nth(2).unwrap_or("").to_string();
                                    if taken.insert(tname) {
                                        generated.push_str(&decl.replacen("PUB ", "pub ", 1));
                                        generated.push('\n');
                                    }
                                }
                                generated.push_str(&f.mimic.replace("PUB ", "pub "));
                                c.push_str(&f.c);
                            }
                            if !c.is_empty() {
                                wrappers.push(format!("{}\n{c}", imp.include_line));
                            }
                        }
                        Err(e) => errs.push((e, span)),
                    }
                }
            }
            _ => {}
        }
    }
    // the namespaces: every `extern "C"` block of this scope moves into one
    let mut spaces: BTreeMap<String, ModuleDecl> = BTreeMap::new();
    let mut kept = Vec::with_capacity(items.len());
    for item in items.drain(..) {
        match item {
            Item::Extern(mut b) if b.abi == "C" => {
                let ns = ns_of(&b);
                let m = spaces.entry(ns.clone()).or_insert_with(|| ModuleDecl { name: ns, is_pub: false, items: Vec::new(), span: b.span, full: b.span });
                m.is_pub |= b.is_pub; // `pub extern`: `lib::c::…` from other modules
                for f in &mut b.fns {
                    f.is_pub = true; // visible to the module that imported it
                }
                m.items.push(Item::Extern(b));
            }
            other => kept.push(other),
        }
    }
    *items = kept;
    // `c::NAME` in this module's functions: constants become their value,
    // globals a call of their getter (`c::errno` reads errno each time)
    let used: std::cell::RefCell<HashSet<String>> = Default::default();
    let rewrite = |e: &mut mimic_syntax::ast::Expr| {
        use mimic_syntax::ast::{Expr, ExprKind};
        use crate::cimport::CConst;
        match &mut e.kind {
            ExprKind::Path(p) if p.len() == 2 => {
                if let Some(c) = constants.get(&p[0]).and_then(|m| m.get(&p[1])) {
                    e.kind = match c {
                        CConst::Int(v) => ExprKind::Int(*v),
                        CConst::Float(v) => ExprKind::Float(*v),
                        CConst::Str(v) => ExprKind::Str(v.clone()),
                    };
                } else if getters.get(&p[0]).is_some_and(|g| g.contains(&p[1])) {
                    used.borrow_mut().insert(format!("mimicw_g_{}", p[1]));
                    let callee = Expr { kind: ExprKind::Path(p.clone()), span: e.span };
                    e.kind = ExprKind::Call { callee: Box::new(callee), args: Vec::new() };
                }
            }
            // `c::Termios { … }`: the fields left out are zero, as `= {0}` in C
            ExprKind::Record { path, fields } if path.len() == 2 => {
                if let Some(zs) = zeros.get(&path[0]).and_then(|m| m.get(&path[1])) {
                    for (f, z) in zs {
                        if !fields.iter().any(|(g, _, _)| g == f)
                            && let Ok(mut v) = mimic_syntax::parser::parse_expr(&z.replace("@NS@", &path[0]))
                        {
                            v.walk_mut(&mut |x| x.span = e.span);
                            fields.push((f.clone(), v, e.span));
                        }
                    }
                }
            }
            // `c::errno()` written out: undo the call added to its callee
            ExprKind::Call { callee, args } if args.is_empty() => {
                if let ExprKind::Call { callee: inner, args: a } = &callee.kind
                    && a.is_empty()
                    && matches!(&inner.kind, ExprKind::Path(p) if p.len() == 2 && getters.get(&p[0]).is_some_and(|g| g.contains(&p[1])))
                {
                    let inner = (**inner).clone();
                    **callee = inner;
                }
            }
            _ => {}
        }
    };
    if !constants.is_empty() || !getters.is_empty() || !zeros.is_empty() {
        for item in items.iter_mut() {
            if let Item::Fn(f) = item {
                f.body.walk_mut(&mut |e| rewrite(e));
                for p in &mut f.params {
                    if let Some(d) = &mut p.default {
                        d.walk_mut(&mut |e| rewrite(e));
                    }
                }
            }
        }
    }
    // the getters used, once each in the whole program (several headers
    // define NULL, EOF, …)
    for sym in used.into_inner() {
        if let Some((include, line)) = getter_c.get(&sym)
            && !wrappers.iter().any(|w| w.contains(&format!(" {sym}(void)")))
        {
            wrappers.push(format!("{include}\n{line}\n"));
        }
    }
    // C constants written without their namespace: declared (never used)
    // so the error for them carries the note and the fix `c::NAME`
    for (ns, consts) in &constants {
        for name in &bare {
            if let Some(c) = consts.get(name)
                && !taken.get(ns).is_some_and(|t| t.contains(name))
            {
                let ty = match c {
                    crate::cimport::CConst::Int(_) => "i64",
                    crate::cimport::CConst::Float(_) => "f64",
                    crate::cimport::CConst::Str(_) => "str",
                };
                let lit = match c {
                    crate::cimport::CConst::Int(_) => "0",
                    crate::cimport::CConst::Float(_) => "0.0",
                    crate::cimport::CConst::Str(_) => "\"\"",
                };
                generated.entry(ns.clone()).or_default().push_str(&format!("pub fn {name}() -> {ty} {{ {lit} }}\n"));
            }
        }
    }
    for (ns, code) in generated {
        if code.is_empty() {
            continue;
        }
        if std::env::var_os("MIMIC_DEBUG_CIMPORT").is_some() {
            eprintln!("== generated for {ns}::\n{code}");
        }
        match mimic_syntax::parser::parse_file(&format!("module generated\n{code}")) {
            Ok(f) => {
                if let Some(m) = spaces.get_mut(&ns) {
                    m.items.extend(f.module.items);
                }
            }
            Err(d) => errs.push((format!("internal error in generated C bindings: {}\n{code}", d.msg), d.span)),
        }
    }
    for (ns, m) in spaces {
        if let Some(Item::Module(own)) = items.iter().find(|i| matches!(i, Item::Module(o) if o.name == ns)) {
            errs.push((format!("`{ns}` is the namespace of the C functions imported here (`{ns}::…`): rename this module, or import with `as` another name"), own.span));
            continue;
        }
        items.push(Item::Module(m));
    }
}

pub fn build(input: &Input, profile: &Profile, target: &Target, emit_ir: bool, emit_net: bool) -> Result<Artifact, Report> {
    // contracts are checked in debug builds and tests, and cost nothing in release builds
    sources::set_contracts(!profile.release || profile.tests);
    let program = load_with(input, target, profile.tests);
    sources::set_contracts(true);
    let program = program?;
    if let Input::Project(p) = input
        && !profile.tests
    {
        crate::modfile::sync(p, &program)?;
    }
    // a function given a function, called from another module: copied for
    // it. Only here, for the code: every tool that loads a program (check,
    // the language server, doc, audit) sees it as written.
    let mut program = program;
    let mut clock = Phases::new();
    program.specialise_across_modules();
    clock.mark("copies");
    // (a link of objects from the cache of machine code per function that
    // fails, as when one was removed or cut short meanwhile: the objects it
    // took from the cache are removed from it, and the build made again
    // once, compiling them anew)
    let out = match codegen_and_link(input, &program, profile, target, emit_ir, emit_net, true) {
        Err(e) if e.starts_with(CACHED_LINK_FAILED) => codegen_and_link(input, &program, profile, target, emit_ir, emit_net, false),
        r => r,
    }
    .map_err(|e| e.trim_start_matches(CACHED_LINK_FAILED).to_string())
    .map_err(|e| Report::from_text(&C::BUILD, &e));
    // the program's tree is let go of beside what comes next (a command
    // that ends here does not wait for it: freeing it took 10% of building
    // a one-line program)
    mimic_syntax::par::free_later(program);
    out
}

/// The start of the error of a link that failed with objects from the cache
/// of machine code per function (build removes them and tries once more).
const CACHED_LINK_FAILED: &str = "\u{0}cached objects\u{0}";

#[allow(clippy::too_many_arguments)]
fn codegen_and_link(
    input: &Input,
    program: &Program,
    profile: &Profile,
    target: &Target,
    emit_ir: bool,
    emit_net: bool,
    first_try: bool,
) -> Result<Artifact, String> {
    if target.is_device_only() {
        return Err(format!(
            "`{}` is a GPU target: a whole program cannot run there; compiling Mimic's array kernels for GPUs is the GPU backend on the roadmap (F8)",
            target.name()
        ));
    }
    if let Some(why) = target.backend_gap() {
        return Err(format!("`{}`: {why}", target.name()));
    }
    let dir = out_dir(input, profile, target);
    fs::create_dir_all(&dir).map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
    // a test build is a program of its own (also for a library)
    let name = if profile.tests { format!("{}-tests", input.name()) } else { input.exe_name() };
    let obj = dir.join(format!("{name}.o"));
    let ir = dir.join(format!("{name}.ll"));
    let net = dir.join(format!("{name}.mnet"));
    let is_exe = input.is_bin() || profile.tests;
    // cross targets: the same CPU/features/ABI as Clang uses for the C side.
    // Not the host: on Windows it has a triple too (the MinGW environment),
    // and Clang's default for that, plain x86-64, would hide this machine's
    // CPU (no AVX2, no FMA: Windows programs ran at 2003 speed)
    let cross = target.name.is_some();
    let (mut cpu, mut features, abi) = match &target.llvm {
        Some(t) => match toolchain::clang_defaults(t) {
            Some((c, f, a)) if cross => (Some(c), Some(f), a),
            Some((_, _, a)) => (None, None, a), /* the host: its own CPU (Settings::native) */
            None => (None, None, None),
        },
        None => (None, None, None),
    };
    // --cpu: a named model replaces the defaults (its features follow from it)
    let portable = profile.cpu.as_deref() == Some("portable");
    let cpu_choice = if portable { portable_cpu(target) } else { profile.cpu.clone() };
    match cpu_choice.as_deref() {
        None if portable => {
            // no family baseline known: the target's default CPU is already portable
            if target.name.is_none() {
                cpu = Some("generic".into());
                features = Some(String::new());
            }
        }
        None => {}
        Some("native") if target.name.is_none() => {}
        Some("native") => return Err(format!("--cpu native only applies to native builds, not `{}`", target.name())),
        Some(c) => {
            check_cpu(target, c)?;
            cpu = Some(c.to_string());
            features = None;
        }
    }
    // eBPF: v4 (Linux 6.6+) is the first generation with signed division,
    // which floored `div` and `%` need
    if target.arch.starts_with("bpf") && cpu.as_deref().is_none_or(|c| c == "generic") {
        cpu = Some("v4".into());
    }
    // unchanged since the last build (sources, the C declarations they
    // import, C sources, flags, target, this compiler): the program is there
    let out = if is_exe {
        dir.join(format!("{name}{}", target.exe_suffix()))
    } else if profile.shared {
        dir.join(toolchain::shared_name(target, &name))
    } else {
        dir.join(format!("lib{name}.a"))
    };
    let stamp = dir.join(format!("{name}.stamp"));
    // profile-guided optimisation: the program instrumented to count what
    // runs, or optimised with the counts stored in the project (pgo.rs)
    let pgo_use = if is_exe && !profile.tests { crate::pgo::to_use(input, profile, target) } else { None };
    let key = build_key(input, program, profile, target, &cpu, &features, &abi, pgo_use.as_ref());
    let header_ok = !profile.emit_header || dir.join(format!("{name}.h")).exists();
    // (not while `mimic check --copies` collects its notes: they come from
    // compiling, and a build reused said "none left", reported by a user)
    if !emit_ir && !emit_net && !mimic_ir::copies::active() && header_ok && out.exists() && objects_there(&obj) && fs::read_to_string(&stamp).is_ok_and(|k| k == key) {
        let kind = if is_exe { ArtifactKind::Executable } else if profile.shared { ArtifactKind::SharedLibrary } else { ArtifactKind::StaticLibrary };
        // (a build reused says again that its profile is out of date)
        if let Some((f, _)) = &pgo_use {
            crate::pgo::warn_stale(f, fs::read_to_string(dir.join(format!("{name}.stale"))).ok().and_then(|t| t.trim().parse().ok()).unwrap_or(0));
        }
        mimic_syntax::timings::note("build", "reused");
        // (its objects from the cache of machine code, used today)
        if let Ok(list) = fs::read_to_string(obj.with_extension("objs")) {
            let objects: Vec<PathBuf> = list.lines().map(PathBuf::from).collect();
            used_objects(&packages::cache_dir().join("objects"), &out, &objects);
        }
        return Ok(Artifact { path: out, kind, note: None });
    }
    let _ = fs::remove_file(&stamp);
    let mut clock = Phases::new();
    let tc = toolchain::select(target);
    clock.mark("toolchain");
    // an executable's release build: the whole runtime as bitcode, optimised
    // with the program (libraries and debug builds link its object file)
    let runtime_bc = match &tc {
        Ok(tc) if is_exe && profile.release && profile.opt > 0 && !profile.coverage && runtime_bitcode_on() => {
            Some(runtime_build(tc, target, profile.release, profile.cpu.as_deref(), profile.frame_pointers, true)?)
        }
        _ => None,
    };
    clock.mark("runtime");
    let stale = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let objs = mimic_codegen::compile(
        program,
        &mimic_codegen::Settings {
            triple: target.llvm.clone(),
            native: target.name.is_none(),
            opt_level: profile.opt,
            leak_check: profile.leak_check,
            memcheck: !profile.release,
            emit_main: is_exe,
            export_pub: !is_exe,
            use_net: profile.net,
            cpu: cpu.clone(),
            features: features.clone(),
            abi: abi.clone(),
            strict_math: profile.strict_math,
            fast_math: profile.fast_math,
            debug_info: !profile.release,
            frame_pointers: profile.frame_pointers,
            coverage: profile.coverage,
            tests: profile.tests,
            // machine code in parts at once (native builds: linked here)
            split: if target.name.is_none() { Some(mimic_toolchain::split_codegen) } else { None },
            // machine code per function, kept (native builds; used when
            // unoptimised: `mimic run`, debug builds)
            // (executables only: a library's objects go into its archive
            // as they are, the program's local names made global in them)
            // (constructors in `.init_array` on ELF, as Clang makes them)
            tune: Some(mimic_toolchain::use_init_array),
            object_cache: (target.name.is_none() && is_exe && !debug_disabled("object-cache")).then(|| (mimic_toolchain::cached_codegen as mimic_codegen::CachedFn, packages::cache_dir().join("objects"))),
            runtime_bc: runtime_bc.clone(),
            size: profile.size,
            pgo: (profile.instrument || pgo_use.is_some()).then(|| mimic_codegen::Pgo {
                profile: pgo_use.as_ref().map(|(f, _)| f.clone()),
                run: mimic_toolchain::run_passes_pgo,
                stale: stale.clone(),
            }),
        },
        &obj,
        emit_ir.then_some(ir.as_path()),
        emit_net.then_some(net.as_path()),
    )?;
    clock.mark("code generation");
    if let Some((f, _)) = &pgo_use {
        let n = stale.load(std::sync::atomic::Ordering::Relaxed);
        crate::pgo::warn_stale(f, n);
        // (kept for the builds that reuse this one)
        let _ = mimic_toolchain::jobs::write_atomic(&dir.join(format!("{name}.stale")), n.to_string().as_bytes());
    }
    let obj = objs[0].clone();
    let parts: Vec<PathBuf> = objs[1..].to_vec();
    if profile.emit_header {
        let h = dir.join(format!("{name}.h"));
        fs::write(&h, c_header(program, &name)).map_err(|e| format!("cannot write {}: {e}", h.display()))?;
    }
    let tc = match tc {
        Ok(tc) => tc,
        // every target LLVM supports gets at least its object file
        Err(why) if target.name.is_some() => {
            let kind = if obj.extension().is_some_and(|e| e == "o") { ArtifactKind::Object } else { ArtifactKind::Assembly };
            return Ok(Artifact { path: obj, kind, note: Some(why) });
        }
        Err(why) => return Err(why),
    };
    // (the runtime is in the program's object already when it went in as bitcode)
    let rt = match runtime_bc {
        Some(_) => None,
        None => Some(runtime_object(&tc, target, profile.release, profile.cpu.as_deref(), profile.frame_pointers)?),
    };
    clock.mark("runtime object");
    let c_objects = compile_c_sources(input, &program.c_sources, &header_dirs(input, None), &tc, target, profile, &dir)?;
    clock.mark("C sources");
    if is_exe {
        let exe = dir.join(format!("{name}{}", target.exe_suffix()));
        let mut objects = vec![obj];
        objects.extend(rt);
        objects.extend(parts);
        objects.extend(c_objects);
        objects.extend(toolchain::static_tls(&tc).map(|t| t.lib));
        // (an instrumented program: the profile runtime that writes its counts)
        if profile.instrument {
            objects.extend(crate::pgo::profile_runtime(&tc, target)?);
        }
        let mut job = LinkJob { objects: &objects, output: &exe, search: Vec::new(), libs: Vec::new(), debug: !profile.release, fast_linker: !profile.release && !debug_disabled("fast-linker"), strip: profile.size };
        if let Input::Project(p) = input {
            job.search = p.manifest.ffi_search.iter().map(|s| p.root.join(s)).collect();
            job.libs = p.manifest.ffi_link.clone();
        }
        // (the objects this build takes from the cache of machine code per
        // function noted as used today before the link, so a pruning by
        // another build meanwhile leaves them)
        let cache = packages::cache_dir().join("objects");
        let cached = objects.iter().any(|o| o.starts_with(&cache));
        if cached {
            used_objects(&cache, &exe, &objects);
        }
        let linked = match run_tool(toolchain::link(&tc, target, &job), "linking") {
            // (the faster linker failed where the usual one may not: it again)
            Err(_) if toolchain::uses_fast_linker(&tc, target, &job) => {
                job.fast_linker = false;
                run_tool(toolchain::link(&tc, target, &job), "linking")
            }
            r => r,
        };
        if let Err(e) = linked {
            if !(cached && first_try) {
                return Err(e);
            }
            for o in objects.iter().filter(|o| o.starts_with(&cache)) {
                let _ = fs::remove_file(o);
            }
            mimic_syntax::timings::note("machine code", "a cached object could not be linked: made again");
            return Err(format!("{CACHED_LINK_FAILED}{e}"));
        }
        toolchain::mac_main_stack(&tc, &exe)?;
        clock.mark("link");
        let _ = mimic_toolchain::jobs::write_atomic(&stamp, key.as_bytes());
        // (the cache pruned after the link, which needed them, never of them)
        if cached {
            prune_objects(&cache, &objects);
        }
        Ok(Artifact { path: exe, kind: ArtifactKind::Executable, note: None })
    } else {
        let mut members = vec![obj];
        members.extend(rt);
        members.extend(parts);
        members.extend(c_objects);
        if profile.shared {
            // a shared library exporting the `extern "C" fn`s, and nothing else
            let exports: Vec<String> = program
                .fns
                .iter()
                .filter_map(|f| match &f.kind {
                    mimic_check::FnKind::User(d) if d.export_c && program.mods[f.module].package == program.root_package => Some(d.name.clone()),
                    _ => None,
                })
                .collect();
            if exports.is_empty() {
                return Err("a shared library exports the project's `extern \"C\" fn`s, and it has none".into());
            }
            members.extend(toolchain::static_tls(&tc).map(|t| t.lib));
            let mut job = LinkJob { objects: &members, output: &out, search: Vec::new(), libs: Vec::new(), debug: !profile.release, fast_linker: false, strip: false };
            if let Input::Project(p) = input {
                job.search = p.manifest.ffi_search.iter().map(|s| p.root.join(s)).collect();
                job.libs = p.manifest.ffi_link.clone();
            }
            let _ = fs::remove_file(&out);
            run_tool(toolchain::link_shared(&tc, target, &job, &exports, &dir)?, "linking the shared library")?;
            let _ = mimic_toolchain::jobs::write_atomic(&stamp, key.as_bytes());
            return Ok(Artifact { path: out, kind: ArtifactKind::SharedLibrary, note: None });
        }
        // library: static archive of the program object + runtime
        let lib = dir.join(format!("lib{name}.a"));
        let _ = fs::remove_file(&lib);
        toolchain::archive(&tc, target, &lib, &members)?;
        let _ = mimic_toolchain::jobs::write_atomic(&stamp, key.as_bytes());
        Ok(Artifact { path: lib, kind: ArtifactKind::StaticLibrary, note: None })
    }
}

/// How long an object of the cache of machine code per function is kept
/// unused, and how many bytes the cache holds at most (the least recently
/// used go first past it).
const OBJECTS_KEPT_DAYS: u64 = 30;
const OBJECTS_MAX_BYTES: u64 = 2 << 30;

/// Today, as days since 1970 (the cache's record of use is by the day).
fn today() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() / 86400)
}

/// Note that the program `exe` was linked from `objects` today: a list of
/// the cache's objects it used, `used/<day>-<program>.list` (one per
/// program and day, written whole). The objects themselves are never
/// touched: on macOS an executable's debug map records each object's
/// time, and the debugger checks it.
fn used_objects(cache: &Path, exe: &Path, objects: &[PathBuf]) {
    let dir = cache.join("used");
    if fs::create_dir_all(&dir).is_err() {
        return;
    }
    let names: String = objects.iter().filter(|o| o.starts_with(cache)).filter_map(|o| o.file_stem()).map(|n| format!("{}\n", n.to_string_lossy())).collect();
    let file = dir.join(format!("{}-{}.list", today(), blake3_key(exe.to_string_lossy().as_bytes())));
    let _ = mimic_toolchain::jobs::write_atomic(&file, names.as_bytes());
}

/// Prune the cache of machine code per function (`cache/objects`), once a
/// day at most: objects no build used in the last OBJECTS_KEPT_DAYS days
/// (by the lists of used_objects), then the least recently used while it
/// holds more than OBJECTS_MAX_BYTES, and files left by a build that
/// stopped midway. Never `keep` (the build's own), anything made in the
/// last hour, nor the objects of a list written in the last hour (a build
/// notes its objects before it links: one running now may be about to link
/// them; should one still go missing, that build is made again without the
/// cache).
pub fn prune_objects(cache: &Path, keep: &[PathBuf]) {
    let mark = cache.join("pruned");
    let hour = std::time::Duration::from_secs(3600);
    let now = std::time::SystemTime::now();
    if fs::metadata(&mark).and_then(|m| m.modified()).is_ok_and(|t| now.duration_since(t).is_ok_and(|d| d < hour * 24)) {
        return;
    }
    let _ = fs::write(&mark, b"");
    let day = today();
    // the last day each object was used
    let mut used: std::collections::HashMap<String, u64> = std::collections::HashMap::new();
    // (the objects of lists written in the last hour: builds linking now)
    let mut busy: std::collections::HashSet<String> = std::collections::HashSet::new();
    for f in fs::read_dir(cache.join("used")).into_iter().flatten().flatten() {
        let name = f.file_name().to_string_lossy().into_owned();
        let Some(d) = name.split('-').next().and_then(|d| d.parse::<u64>().ok()) else { continue };
        if day.saturating_sub(d) > OBJECTS_KEPT_DAYS {
            let _ = fs::remove_file(f.path());
            continue;
        }
        let recent = f.metadata().and_then(|m| m.modified()).ok().and_then(|t| now.duration_since(t).ok()).is_some_and(|a| a < hour);
        for h in fs::read_to_string(f.path()).unwrap_or_default().lines() {
            let e = used.entry(h.to_string()).or_insert(d);
            *e = (*e).max(d);
            if recent {
                busy.insert(h.to_string());
            }
        }
    }
    let keep: std::collections::HashSet<&Path> = keep.iter().map(PathBuf::as_path).collect();
    let mut files: Vec<(u64, u64, PathBuf)> = Vec::new();
    for sub in fs::read_dir(cache).into_iter().flatten().flatten() {
        if sub.file_name() == "used" {
            continue;
        }
        for f in fs::read_dir(sub.path()).into_iter().flatten().flatten() {
            let p = f.path();
            let Ok(m) = f.metadata() else { continue };
            let age = m.modified().ok().and_then(|t| now.duration_since(t).ok()).unwrap_or_default();
            if age < hour || keep.contains(p.as_path()) {
                continue;
            }
            if p.extension().is_none_or(|e| e != "o") {
                let _ = fs::remove_file(&p); // (a build's half-written object)
                continue;
            }
            let stem = p.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
            if busy.contains(&stem) {
                continue;
            }
            // (never listed: made by a build that did not link, or before the
            // lists; its own time says when)
            let last = used.get(&stem).copied().unwrap_or(day.saturating_sub(age.as_secs() / 86400));
            if day.saturating_sub(last) > OBJECTS_KEPT_DAYS {
                let _ = fs::remove_file(&p);
            } else {
                files.push((last, m.len(), p));
            }
        }
    }
    let mut total: u64 = files.iter().map(|f| f.1).sum();
    files.sort();
    for (_, n, p) in files {
        if total <= OBJECTS_MAX_BYTES {
            break;
        }
        if fs::remove_file(&p).is_ok() {
            total -= n;
        }
    }
}

/// Whether a build's objects are still there: its object file, or every
/// object of the list written when they came from the cache (kept for the
/// debugger, which reads their debug information).
fn objects_there(obj: &Path) -> bool {
    obj.exists() || fs::read_to_string(obj.with_extension("objs")).is_ok_and(|l| l.lines().all(|o| Path::new(o).exists()))
}

// The variables the compiler reads that change the code it makes: each is
// part of a build's key, so a build with another value is made anew, never
// taken from the cache. Every `MIMIC_…` variable the compiler's crates read
// must have a file in `crates/mimic-cli/switches/` (named after it, one
// line saying what it does; `build.rs` gathers them, `code_switches_complete`
// checks).
include!(concat!(env!("OUT_DIR"), "/code_switches.rs"));

/// What a build's output depends on, as one key: every source file, the C
/// declarations imported from headers, the C sources compiled with it, the
/// profile, the target and CPU, the project's link settings, and this
/// compiler (its runtime is inside it). BLAKE3, read as the sources go by
/// (no copy of them all into one text): a build made on one machine may one
/// day serve another, where a key two programs share must be infeasible to
/// make; every part goes in with its length, so no two splits of the same
/// bytes give one key.
#[allow(clippy::too_many_arguments)]
fn build_key(input: &Input, p: &Program, profile: &Profile, target: &Target, cpu: &Option<String>, features: &Option<String>, abi: &Option<String>, pgo: Option<&(PathBuf, Vec<u8>)>) -> String {
    let mut h = blake3::Hasher::new();
    let mut part = |bytes: &[u8]| {
        h.update(&(bytes.len() as u64).to_le_bytes());
        h.update(bytes);
    };
    // (a key made another way is another key: caches made before it miss)
    part(b"build-key-v2");
    // the stored profile's counts are an input like the sources: a new
    // profile, a new build (pgo.rs)
    if let Some((f, bytes)) = pgo {
        part(b"pgo");
        part(f.to_string_lossy().as_bytes());
        part(bytes);
    }
    for f in &p.files {
        part(f.path.to_string_lossy().as_bytes());
        part(f.src.as_bytes());
    }
    let mut text = String::new();
    for f in &p.fns {
        if let mimic_check::FnKind::Extern { decl, trusted } = &f.kind {
            text.push_str(&format!("{decl:?}{trusted}\0"));
        }
    }
    for c in &p.c_sources {
        part(c.to_string_lossy().as_bytes());
        part(&fs::read(c).unwrap_or_default());
    }
    if let Input::Project(pr) = input {
        text.push_str(&format!("{:?}{:?}", pr.manifest.ffi_link, pr.manifest.ffi_search));
    }
    // switches that change the code made (the IR, parts turned off for tests)
    for v in CODE_SWITCHES {
        text.push_str(&format!("|{v}={}", std::env::var(v).unwrap_or_default()));
    }
    let exe = std::env::current_exe().ok().and_then(|e| fs::metadata(e).ok());
    let compiler = exe.map(|m| format!("{}:{:?}", m.len(), m.modified().ok())).unwrap_or_default();
    text.push_str(&format!(
        "{}|{}|{}|{}|{}|{}|{}|{}|{}|{}|{}|{}|{}|{}|{:?}|{:?}|{:?}|{:?}|{}|{}",
        profile.release,
        profile.size,
        profile.net,
        profile.opt,
        profile.leak_check,
        profile.strict_math,
        profile.fast_math,
        profile.tests,
        profile.shared,
        profile.emit_header,
        profile.frame_pointers,
        profile.coverage,
        profile.instrument,
        target.name(),
        target.llvm,
        cpu,
        features,
        abi,
        compiler,
        env!("CARGO_PKG_VERSION")
    ));
    part(text.as_bytes());
    h.finalize().to_hex()[..32].to_string()
}

/// A key for a cache that may one day be shared between machines: BLAKE3,
/// 128 of its bits as 32 hex digits.
fn blake3_key(bytes: &[u8]) -> String {
    blake3::hash(bytes).to_hex()[..32].to_string()
}

/// A C header declaring every `extern "C" fn` of the program.
pub fn c_header(p: &Program, name: &str) -> String {
    use mimic_syntax::ast::Type;
    let cty = |t: &Type, ret: bool| -> String {
        match t {
            Type::Named(n, _) => match n.as_str() {
                "i8" | "i16" | "i32" | "i64" => format!("int{}_t", &n[1..]),
                "u8" | "u16" | "u32" | "u64" => format!("uint{}_t", &n[1..]),
                "isize" => "intptr_t".into(),
                "usize" => "size_t".into(),
                "f32" => "float".into(),
                "f64" => "double".into(),
                "bool" => "bool".into(),
                "c_char" => "char".into(),
                "cstr" if ret => "char *".into(),
                "cstr" => "const char *".into(),
                _ => "void *".into(),
            },
            _ => "void *".into(),
        }
    };
    let guard = format!("{}_H", name.to_uppercase().replace(|c: char| !c.is_ascii_alphanumeric(), "_"));
    let mut out = format!(
        "/* {name}.h: generated by mimic. Functions exported with `extern \"C\" fn`.\n * Strings returned to C are malloc'd copies: free() them. */\n\
         #ifndef {guard}\n#define {guard}\n\n#include <stdbool.h>\n#include <stddef.h>\n#include <stdint.h>\n\n\
         #ifdef __cplusplus\nextern \"C\" {{\n#endif\n\n"
    );
    for f in &p.fns {
        let mimic_check::FnKind::User(d) = &f.kind else { continue };
        if !d.export_c || p.mods[f.module].package != p.root_package {
            continue;
        }
        let ret = d.ret.as_ref().map(|t| cty(t, true)).unwrap_or_else(|| "void".into());
        let params: Vec<String> = d.params.iter().map(|prm| format!("{} {}", prm.ty.as_ref().map(|t| cty(t, false)).unwrap_or_default(), prm.name)).collect();
        out.push_str(&format!("{ret} {}({});\n", d.name, if params.is_empty() { "void".into() } else { params.join(", ") }));
    }
    out.push_str("\n#ifdef __cplusplus\n}\n#endif\n\n#endif\n");
    out
}

/// Compile the project's C sources (`ffi { sources = [...] }`) for the target,
/// in parallel; an object is reused while it is newer than its source and was
/// built with the same flags.
fn compile_c_sources(
    input: &Input,
    extra: &[PathBuf],
    include_dirs: &[PathBuf],
    tc: &Toolchain,
    target: &Target,
    profile: &Profile,
    dir: &Path,
) -> Result<Vec<PathBuf>, String> {
    let (mut sources, mut cflags): (Vec<(String, PathBuf)>, Vec<String>) = (Vec::new(), Vec::new());
    if let Input::Project(p) = input {
        sources.extend(p.manifest.ffi_sources.iter().map(|s| (s.clone(), p.root.join(s))));
        cflags.extend(p.manifest.ffi_cflags.iter().cloned());
    }
    sources.extend(extra.iter().map(|e| (e.file_name().unwrap_or_default().to_string_lossy().into_owned(), e.clone())));
    if sources.is_empty() {
        return Ok(Vec::new());
    }
    let out_dir = dir.join("c");
    fs::create_dir_all(&out_dir).map_err(|e| format!("cannot create {}: {e}", out_dir.display()))?;
    let mut flags: Vec<String> = vec![if profile.release { "-O2".into() } else { "-O0".into() }, "-g".into()];
    flags.extend(include_dirs.iter().filter(|d| !d.as_os_str().is_empty()).map(|d| format!("-I{}", d.display())));
    flags.extend(cflags);
    let stamp = mimic_syntax::cache_key(format!("{flags:?}{:?}", target.llvm).as_bytes());
    let jobs: Vec<(PathBuf, PathBuf)> = sources
        .into_iter()
        .map(|(s, src)| {
            let obj = out_dir.join(format!("{}-{stamp}.o", s.replace(['/', '\\', '.'], "_")));
            (src, obj)
        })
        .collect();
    let errors = std::sync::Mutex::new(Vec::new());
    std::thread::scope(|scope| {
        let mut compiling = Vec::new();
        for (src, obj) in &jobs {
            let (flags, errors) = (&flags, &errors);
            compiling.push(scope.spawn(move || {
                let fresh = match (fs::metadata(src).and_then(|m| m.modified()), fs::metadata(obj).and_then(|m| m.modified())) {
                    (Ok(s), Ok(o)) => o >= s,
                    (Err(e), _) => {
                        errors.lock().unwrap().push(format!("cannot read C source {}: {e}", src.display()));
                        return;
                    }
                    _ => false,
                };
                if fresh {
                    return;
                }
                let mut c = toolchain::cc(tc, target);
                c.args(flags).arg("-c").arg(src).arg("-o").arg(obj);
                if let Err(e) = run_tool(c, &format!("compiling {}", src.display())) {
                    errors.lock().unwrap().push(e);
                }
            }));
        }
        // (joined, never detached: see mimic_syntax::par::join_all)
        mimic_syntax::par::join_all(compiling);
    });
    let errors = errors.into_inner().unwrap();
    if !errors.is_empty() {
        return Err(errors.join("\n"));
    }
    Ok(jobs.into_iter().map(|(_, o)| o).collect())
}

/// `--cpu portable`: the oldest model of the target's CPU family, so one binary
/// runs on every machine of that family.
fn portable_cpu(target: &Target) -> Option<String> {
    let arch = if target.name.is_none() { std::env::consts::ARCH } else { target.arch.as_str() };
    let apple = target.name.is_none() && cfg!(target_os = "macos") || target.is_apple();
    match arch {
        "aarch64" | "arm64" if apple => Some("apple-m1".into()),
        "x86_64" => Some("x86-64-v2".into()),
        _ => None,
    }
}

/// `--cpu` must name a model LLVM knows for the target.
fn check_cpu(target: &Target, cpu: &str) -> Result<(), String> {
    let triple = target.llvm.clone().unwrap_or_else(|| format!("{}-{}", std::env::consts::ARCH, std::env::consts::OS));
    let triple = mimic_toolchain::llvm_triple(&triple).triple;
    // aliases count (apple-m3 is an alias LLVM accepts)
    if mimic_toolchain::cpu_valid(&triple, cpu) != Some(false) {
        return Ok(());
    }
    let Some(list) = mimic_toolchain::cpus(&triple, false) else { return Ok(()) };
    let names: Vec<&str> = list.iter().map(|(n, _)| n.as_str()).collect();
    let hint = mimic_syntax::closest(cpu, names.iter().copied()).map(|b| format!("; did you mean `{b}`?")).unwrap_or_default();
    Err(format!("unknown CPU `{cpu}` for `{}`{hint} (run `mimic targets --cpus {}`)", target.name(), target.arch))
}

/// Resolve the CLI's notion of "current project" or a given file.
pub fn input_from(file: Option<&Path>) -> Result<Input, String> {
    if let Some(f) = file {
        if !f.is_file() {
            return Err(format!("error: no such file: {}", f.display()));
        }
        if f.extension().is_none_or(|e| e != "mim") {
            return Err(format!("error: {} is not a .mim file", f.display()));
        }
        return Ok(Input::File(f.to_path_buf()));
    }
    let cwd = std::env::current_dir().map_err(|e| e.to_string())?;
    let root = mimic_project::find_root(&cwd).ok_or_else(|| {
        format!("error: could not find `{MANIFEST}` in {} or any parent directory\n  = help: create a project with `mimic create <name>` or `mimic init`, or pass a file: `mimic run file.mim`", cwd.display())
    })?;
    Ok(Input::Project(Box::new(Project::load(&root)?)))
}

/// For `mimic check <file>`: a file inside a project is checked with its
/// project (a library module means nothing alone, and editors check the
/// file they show); anything else as `input_from`.
pub fn input_for_check(file: Option<&Path>) -> Result<Input, String> {
    if let Some(f) = file
        && f.is_file()
        && let Ok(abs) = fs::canonicalize(f)
        && let Some(root) = abs.parent().and_then(mimic_project::find_root)
        && abs.starts_with(root.join("src"))
    {
        return Ok(Input::Project(Box::new(Project::load(&root)?)));
    }
    input_from(file)
}

/// `mimic run <file>`: a file of a project's `src/` whose module is not
/// `main` runs with its project, from that module's `fn main` (a probe or
/// a tool kept beside the program); any other file as [`input_from`] has it.
pub fn input_for_run(file: Option<&Path>) -> Result<Input, String> {
    if let Some(f) = file
        && let Ok(Input::Project(mut p)) = input_for_check(Some(f))
        && let Some(m) = fs::read_to_string(f).ok().and_then(|src| module_of(&src))
        && m != "main"
    {
        p.entry = Some(m);
        return Ok(Input::Project(p));
    }
    input_from(file)
}

/// The module a source file declares (`module m` or `§ m`), from its text.
pub fn module_of(src: &str) -> Option<String> {
    src.lines()
        .map(str::trim)
        .find_map(|l| l.strip_prefix("module ").or_else(|| l.strip_prefix("§ ")).map(|m| m.split_whitespace().next().unwrap_or("").to_string()))
        .filter(|m| !m.is_empty())
}

/// Compile a raw `.mnet` interaction-net file into an executable that reduces `@main`.
pub fn build_net(file: &Path, release: bool) -> Result<PathBuf, String> {
    let src = fs::read_to_string(file).map_err(|e| format!("cannot read {}: {e}", file.display()))?;
    let book = mimic_net::parse(&src).map_err(|e| format!("error: {}:{e}", file.display()))?;
    let enc = mimic_net::encode(&book).map_err(|e| format!("error: {}: {e}", file.display()))?;
    let entry = enc.id("main").ok_or_else(|| format!("error: {}: no @main definition", file.display()))?;
    let target = Target::host();
    let abs = fs::canonicalize(file).unwrap_or_else(|_| file.to_path_buf());
    let h = mimic_syntax::fnv1a(abs.to_string_lossy().as_bytes());
    let stem = file.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_else(|| "net".into());
    let dir = packages::cache_dir().join("net").join(format!("{stem}-{h:08x}")).join(if release { "release" } else { "debug" });
    fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let c_src = dir.join("main.c");
    fs::write(&c_src, mimic_net::emit_c_main(&enc, entry, !release)).map_err(|e| e.to_string())?;
    let tc = toolchain::select(&target)?;
    let rt = runtime_object(&tc, &target, release, None, false)?;
    let main_obj = dir.join("main.o");
    let mut c = toolchain::cc(&tc, &target);
    c.args(["-c", if release { "-O2" } else { "-O0" }]).arg(&c_src).arg("-o").arg(&main_obj);
    run_tool(c, "compiling the net")?;
    let exe = dir.join(&stem);
    let mut objects = vec![main_obj, rt];
    objects.extend(toolchain::static_tls(&tc).map(|t| t.lib));
    let job = LinkJob { objects: &objects, output: &exe, search: Vec::new(), libs: Vec::new(), debug: !release, fast_linker: false, strip: false };
    run_tool(toolchain::link(&tc, &target, &job), "linking the net")?;
    Ok(exe)
}

#[cfg(test)]
mod std_tests {
    /// Every standard module the compiler writes a call to itself (a
    /// string `"math::to_bits"` in its sources) is loaded whatever the
    /// program names: it is in `STD_ALWAYS`.
    #[test]
    fn std_modules_the_compiler_calls_are_always_loaded() {
        let parts = super::StdParts::make(&super::prelude_file().ast);
        let modules: Vec<&str> = parts.parts.iter().filter_map(|p| p.module.as_deref()).collect();
        assert!(modules.contains(&"math") && modules.contains(&"ui"), "{modules:?}");
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
        let mut missing = Vec::new();
        for krate in ["mimic-syntax", "mimic-check", "mimic-ir", "mimic-codegen"] {
            for f in std::fs::read_dir(root.join(krate).join("src")).unwrap().flatten() {
                let src = std::fs::read_to_string(f.path()).unwrap_or_default();
                // `"module::name"`, the whole string
                for (i, _) in src.match_indices("::") {
                    let before = &src[..i];
                    let Some(q) = before.rfind('"') else { continue };
                    let module = &before[q + 1..];
                    let after = &src[i + 2..];
                    let name_len = after.find(|c: char| !(c.is_ascii_alphanumeric() || c == '_')).unwrap_or(after.len());
                    if name_len == 0 || !after[name_len..].starts_with('"') || !modules.contains(&module) {
                        continue;
                    }
                    if !super::STD_ALWAYS.contains(&module) {
                        missing.push(format!("{}: {module}::{}", f.path().display(), &after[..name_len]));
                    }
                }
            }
        }
        assert!(missing.is_empty(), "standard modules the compiler calls, not in STD_ALWAYS: {missing:?}");
    }

    /// The prelude read back from its parts (as the cache keeps them) is
    /// the prelude parsed, item for item in the same order.
    #[test]
    fn std_parts_read_back_whole() {
        let parsed = mimic_syntax::parser::parse_file(super::PRELUDE).unwrap();
        let made = super::StdParts::make(&parsed);
        let parts = super::StdParts::decode(&made.encode()).unwrap();
        assert!(made.rows.len() > 500 && parts.rows.len() == made.rows.len());
        assert!(parts.rows.iter().zip(&made.rows).all(|(a, b)| a.path == b.path && a.sig == b.sig && a.line == b.line && a.is_pub == b.is_pub && a.is_extern == b.is_extern));
        let back = parts.file(|_| true).unwrap();
        assert_eq!(format!("{:?}", back.module), format!("{:?}", parsed.module));
        // (every module left out: its types only)
        let none = parts.file(|_| false).unwrap();
        let shells: Vec<&mimic_syntax::ast::ModuleDecl> = none.module.items.iter().filter_map(|it| if let mimic_syntax::ast::Item::Module(m) = it { Some(m) } else { None }).collect();
        assert!(shells.iter().any(|m| m.name == "chan" && !m.items.is_empty()));
        assert!(shells.iter().all(|m| m.items.iter().all(|it| matches!(it, mimic_syntax::ast::Item::Type(_) | mimic_syntax::ast::Item::Module(_)))));
        assert!(super::StdParts::decode(&super::StdParts::make(&parsed).encode()[..100]).is_none());
    }

    /// The quick reading of a program's words finds what the plain one does.
    #[test]
    fn program_words_as_module_words() {
        let text = "module main\nuse http\npub use std::{json, fs}\n  use\tmath as m\nfn main() {\n    let x = text::split(\"a::b\", 1) // order::sort\n    users::x + _a1::b\n    5::x\n}\nfn useful() { set::new() }\n";
        let mut quick: Vec<&str> = Vec::new();
        super::program_words(text, |w| quick.push(w));
        let mut plain: Vec<&str> = Vec::new();
        super::module_words(text, false, |w| plain.push(w));
        quick.sort();
        quick.dedup();
        plain.sort();
        plain.dedup();
        assert_eq!(quick, plain);
        for w in ["http", "json", "fs", "math", "text", "order", "users", "_a1", "set", "a"] {
            assert!(quick.contains(&w), "{w} in {quick:?}");
        }
        assert!(!quick.contains(&"useful") && !quick.contains(&"main"), "{quick:?}");
    }

    /// Only the standard modules a program names are loaded, with those
    /// they name in turn.
    #[test]
    fn std_trimmed_to_what_is_named() {
        let file = |src: &str| mimic_check::SourceFile {
            path: "main.mim".into(),
            display: "main.mim".into(),
            src: src.into(),
            ast: mimic_syntax::parser::parse_file(src).unwrap(),
            package: "main".into(),
        };
        // (the modules loaded: those with their functions, not their types alone)
        let mods = |sf: &mimic_check::SourceFile| -> Vec<String> {
            use mimic_syntax::ast::Item;
            sf.ast.module.items.iter().filter_map(|it| if let Item::Module(m) = it && m.items.iter().any(|i| matches!(i, Item::Fn(_) | Item::Extern(_))) { Some(m.name.clone()) } else { None }).collect()
        };
        let hello = super::trimmed_prelude(&[file("module main\nfn main() { print(1) }\n")]);
        let kept = mods(&hello);
        assert!(kept.iter().any(|m| m == "math") && !kept.iter().any(|m| m == "ui" || m == "http"), "{kept:?}");
        let web = super::trimmed_prelude(&[file("module main\nfn main() { print(http::ok(\"x\").status) }\n")]);
        let kept = mods(&web);
        // (http names json)
        assert!(kept.iter().any(|m| m == "http") && kept.iter().any(|m| m == "json"), "{kept:?}");
    }

    /// No thread of the compiler has its handle dropped as it is started:
    /// that detaches it, and detaching threads as they ended crashed the
    /// compiler inside pthread_detach on Linux (SIGSEGV with no message,
    /// about one `mimic check` in a few thousand; too rare for a test to
    /// meet it, so the pattern itself is refused). A handle is kept: bound
    /// (`let t = …`, not `let _ = …`), pushed to be joined, or given to
    /// `mimic_syntax::par::let_run`; values are freed with `par::free_later`.
    #[test]
    fn no_thread_detached_as_it_starts() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
        let mut bad = Vec::new();
        for krate in std::fs::read_dir(&root).unwrap().flatten() {
            let Ok(dir) = std::fs::read_dir(krate.path().join("src")) else { continue };
            for f in dir.flatten() {
                let path = f.path();
                if path.extension().is_none_or(|e| e != "rs") {
                    continue;
                }
                let src = std::fs::read_to_string(&path).unwrap_or_default();
                let lines: Vec<&str> = src.lines().collect();
                for (n, line) in lines.iter().enumerate() {
                    let code = line.split("//").next().unwrap_or("").trim();
                    // a thread started: `thread::spawn(…)`, or a builder's
                    // chain (its first line is the one judged); a process's
                    // `.spawn()` takes nothing
                    let spawns = code.contains("thread::spawn(") || code.contains(".spawn(|") || code.contains(".spawn(move") || code.contains(".spawn_scoped(") || code.contains("thread::Builder::new()");
                    if !spawns || code.starts_with('.') {
                        continue;
                    }
                    // (a chain ending on a later line: judged here, at its first)
                    let kept = (code.starts_with("let ") && !code.starts_with("let _ =") && !code.starts_with("let _="))
                        || code.starts_with("if let ")
                        || code.contains("push(")
                        || code.contains("let_run(")
                        || code.contains("(joined");
                    let marked = line.contains("(joined") || n > 0 && lines[n - 1].contains("(joined");
                    if !kept && !marked {
                        bad.push(format!("{}:{}: {}", path.display(), n + 1, line.trim()));
                    }
                }
            }
        }
        assert!(bad.is_empty(), "thread handles dropped as the thread starts (keep and join them, or use mimic_syntax::par::let_run):\n{}", bad.join("\n"));
    }

    /// Every `MIMIC_…` variable the compiler's crates read is a part of the
    /// build's key ([`super::CODE_SWITCHES`]): a switch left out made a
    /// build with it on come from the cache of one with it off.
    #[test]
    fn code_switches_complete() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
        let mut missing = Vec::new();
        for krate in ["mimic-ir", "mimic-codegen", "mimic-check", "mimic-net"] {
            let Ok(dir) = std::fs::read_dir(root.join(krate).join("src")) else { continue };
            for f in dir.flatten() {
                let src = std::fs::read_to_string(f.path()).unwrap_or_default();
                for (k, _) in src.match_indices("(\"MIMIC_") {
                    let name: String = src[k + 2..].chars().take_while(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || *c == '_').collect();
                    let call = &src.as_bytes()[k.saturating_sub(8)..k];
                    if (call.ends_with(b"var") || call.ends_with(b"var_os")) && !super::CODE_SWITCHES.contains(&name.as_str()) {
                        missing.push(format!("{name} ({}): add the file crates/mimic-cli/switches/{name}", f.path().display()));
                    }
                }
            }
        }
        assert!(missing.is_empty(), "variables the compiler reads, not in the build's key: {missing:?}");
    }

    use super::*;

    /// Type inference with its walks tried on all threads (`MIMIC_PAR_INFER`)
    /// gives what it gives on one: every specialisation, type id, message
    /// and conversion, for the corpus's programs checked as one program.
    /// Each way in a process of its own (this test run again), so each
    /// gives out the type ids from empty tables; on four threads.
    #[test]
    fn inference_on_threads_is_inference_on_one() {
        const CHILD: &str = "MIMIC_TEST_INFER_CHILD";
        let bench = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../bench");
        let dir = std::env::temp_dir().join(format!("mimic-par-infer-{}", std::process::id()));
        if let Some(way) = std::env::var_os(CHILD) {
            // (the child: MIMIC_PAR_INFER and MIMIC_THREADS as the parent set them)
            assert!(mimic_syntax::par::threads() >= 2 || way == "0");
            let p = load(&Input::File(Path::new(&std::env::var("MIMIC_TEST_INFER_FILE").unwrap()).to_path_buf())).unwrap_or_else(|r| panic!("{}", r.human()));
            let roots = mimic_check::types::default_roots(&p, false);
            let info = mimic_check::types::infer(&p, &roots);
            // (on threads, the ways that differ most from one thread's were
            // taken: walks with their types' ids rewritten, walks tried
            // again reading the results before them)
            if way == "1" {
                let (remapped, ahead) = mimic_check::types::parallel_counts();
                assert!(remapped > 0 && ahead > 0, "walks remapped {remapped}, tried ahead {ahead}");
            }
            let out = mimic_check::types::describe(&p, &info);
            fs::write(std::env::var("MIMIC_TEST_INFER_OUT").unwrap(), out).unwrap();
            return;
        }
        let mut dirs: Vec<PathBuf> = fs::read_dir(&bench).unwrap().map(|e| e.unwrap().path()).collect();
        dirs.sort();
        let mut text = String::from("module main\n\n");
        let mut mains = Vec::new();
        for d in dirs {
            let name = d.file_name().unwrap().to_string_lossy().to_string();
            let Ok(src) = fs::read_to_string(d.join("main.mim")) else { continue };
            // (the held-out programs are never used; programs naming other modules or C cannot be moved)
            if name == "heldout" || src.lines().any(|l| l.starts_with("use ") || l.starts_with("extern ") || l.starts_with("trusted ")) {
                continue;
            }
            let body = src.split_once('\n').map_or("", |(_, b)| b).replace("\nfn main()", "\npub fn main()");
            // (named as `corpus_program` in tests/golden.rs names them: a
            // module may not be named as a primitive, `matmul`)
            text.push_str(&format!("module {name}_0 {{\n{body}\n}}\n"));
            mains.push(format!("{name}_0"));
        }
        text.push_str("fn main() {\n");
        for m in mains {
            text.push_str(&format!("    {m}::main()\n"));
        }
        text.push_str("}\n");
        fs::create_dir_all(&dir).unwrap();
        let f = dir.join("corpus.mim");
        fs::write(&f, text).unwrap();
        let run = |way: &str| {
            let out = dir.join(format!("types-{way}.txt"));
            let status = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "driver::std_tests::inference_on_threads_is_inference_on_one", "--test-threads=1"])
                .env(CHILD, way)
                .env("MIMIC_PAR_INFER", way)
                .env("MIMIC_THREADS", if way == "1" { "4" } else { "1" })
                .env("MIMIC_TEST_INFER_FILE", &f)
                .env("MIMIC_TEST_INFER_OUT", &out)
                .status()
                .unwrap();
            assert!(status.success(), "the run with MIMIC_PAR_INFER={way} failed");
            fs::read_to_string(out).unwrap()
        };
        let (one, many) = (run("0"), run("1"));
        fs::remove_dir_all(&dir).unwrap();
        assert!(one.contains("tuples [") && one.len() > 10_000, "{}", &one[..one.len().min(500)]);
        if one != many {
            let (a, b) = one.lines().zip(many.lines()).find(|(a, b)| a != b).unwrap_or(("(lengths differ)", ""));
            panic!("inference on threads differs from one thread:\n  one:  {a:.400}\n  many: {b:.400}");
        }
    }

    /// The prelude's parse kept on disk reads back as the parse itself.
    #[test]
    fn the_prelude_reads_back_as_parsed() {
        let ast = parse_file(PRELUDE).unwrap();
        let back = mimic_syntax::store::decode(&mimic_syntax::store::encode(&ast)).expect("the prelude's bytes decode");
        assert!(format!("{ast:?}") == format!("{back:?}"), "the prelude read back differs from its parse");
    }

    /// Programs skip checking the standard library's own function bodies;
    /// this checks all of them (names, types of every annotated function).
    #[test]
    fn the_standard_library_checks() {
        let (p, diags) = Program::build(vec![prelude_file()], "std");
        assert!(diags.is_empty(), "{:?}", diags.iter().map(|d| &d.diag.msg).collect::<Vec<_>>());
        let mut p = p;
        let n = mimic_check::normalize(&mut p);
        assert!(n.is_empty(), "{:?}", n.iter().map(|d| &d.diag.msg).collect::<Vec<_>>());
        let d = mimic_check::check(&p, &Options { require_main: false, check_std: true });
        assert!(d.is_empty(), "{:?}", d.iter().map(|d| (&d.diag.msg, d.diag.span.line)).collect::<Vec<_>>());
        let t = mimic_check::types::check_types(&p, true);
        assert!(t.is_empty(), "{:?}", t.iter().map(|d| (&d.diag.msg, d.diag.span.line)).collect::<Vec<_>>());
    }
}

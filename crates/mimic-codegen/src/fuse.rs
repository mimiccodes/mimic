//! Kernel fusion: a chain of elementwise array operations compiles to ONE
//! loop that computes each element in registers, instead of one pass (and one
//! temporary array) per operation. A reduction at the end (`+/ ×/ ⌈/ ⌊/ ≢`)
//! fuses too, so `xs × xs + 1 ▷ +/` allocates nothing at all.
//!
//! The loop body is a generated `kernel(ctx, lo, hi)` run by the runtime's
//! thread pool with its fixed-size chunks, so results — floating-point sums
//! included — are identical for any number of threads.
//!
//! `let` bindings of array expressions that are only ever used inside other
//! fusible expressions are not materialised either: they are substituted at
//! their uses ("lazy lets"), which is what lets a Monte-Carlo pipeline written
//! as several `let`s run as one pass over no memory.

use super::*;

/// Element type of a numeric vector the kernels can read and write directly.
pub(crate) fn num_el(t: Ty) -> Option<El> {
    match t {
        Ty::Arr(e @ (El::I64 | El::F64 | El::Bool | El::F32 | El::I32 | El::Int(_)), _) => Some(e),
        _ => None,
    }
}

/// A list of complex numbers' element type.
pub(crate) fn cplx_el(t: Ty) -> Option<El> {
    match t {
        Ty::Arr(e @ (El::C64 | El::C128), _) => Some(e),
        _ => None,
    }
}

fn cplx_list(t: Ty) -> bool {
    cplx_el(t).is_some()
}

/// The operator a function of two integers is (`(a, b) => a | b`, either
/// way round, or the parser's lambda for `gather(|)`): one of `+ × ⌈ ⌊ &
/// | ^`, each associative and commutative on integers.
pub(crate) fn int_operator(f: &Expr) -> Option<BinOp> {
    let ExprKind::Lambda { params, body } = &f.kind else { return None };
    let [a, b] = params.as_slice() else { return None };
    if a == b {
        return None;
    }
    let ExprKind::Binary { op: op @ (BinOp::Add | BinOp::Mul | BinOp::Max | BinOp::Min | BinOp::BitAnd | BinOp::BitOr | BinOp::BitXor), lhs, rhs } = &body.kind else { return None };
    let name = |x: &Expr| match &x.kind {
        ExprKind::Path(p) if p.len() == 1 => Some(p[0].clone()),
        _ => None,
    };
    let (l, r) = (name(lhs)?, name(rhs)?);
    ((l == *a && r == *b) || (l == *b && r == *a)).then_some(*op)
}

/// A list whose elements an index reads directly: the numeric ones, and
/// bytes (each reads as an i64).
pub(crate) fn index_el(t: Ty) -> Option<El> {
    match t {
        Ty::Arr(El::U8, _) => Some(El::U8),
        _ => num_el(t),
    }
}

/// Runtime dtype code (`MIM_I64`/`MIM_F64`/`MIM_BOOL`).
pub(crate) fn dtype_of(e: El) -> i32 {
    match e {
        El::F64 => 1,
        El::F32 => 9,
        El::U8 => 8,
        El::I32 => 10,
        El::Int(k) => k.dtype(),
        El::Bool => 2,
        El::C128 => 11,
        El::C64 => 12,
        _ => 0,
    }
}

/// Whether `body` uses `p` only to read its fields (`p.x`), binding no name
/// `p` of its own and making no function (which could keep `p`).
pub(crate) fn fields_only(p: &str, body: &Expr) -> bool {
    let (mut uses, mut reads, mut other) = (0usize, 0usize, false);
    body.walk(&mut |e| match &e.kind {
        ExprKind::Path(q) if q.len() == 1 && q[0] == p => uses += 1,
        ExprKind::Field { base, .. } if matches!(&base.kind, ExprKind::Path(q) if q.len() == 1 && q[0] == p) => reads += 1,
        ExprKind::Lambda { .. } | ExprKind::Arms { .. } | ExprKind::Match { .. } => other = true,
        ExprKind::Block(b) | ExprKind::Unsafe(b) => {
            let mut names = Vec::new();
            b.bound_names(&mut names);
            other |= names.iter().any(|n| n == p);
        }
        _ => {}
    });
    !other && uses == reads
}

/// Whether maps over complex numbers are fused (`MIMIC_COMPLEX_MAPS=0`:
/// the runtime's each, to compare).
pub(crate) fn cplx_maps() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("MIMIC_COMPLEX_MAPS").as_deref() != Ok("0"))
}

/// Whether elementwise operations on matrices are fused
/// (`MIMIC_MATRIX_FUSION=0`: the runtime's, one matrix an operation, to
/// compare).
pub(crate) fn matrix_fusion() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("MIMIC_MATRIX_FUSION").as_deref() != Ok("0"))
}

/// Whether u64's division, order, `⌈ ⌊` and `>>` are computed in fused
/// kernels (`MIMIC_U64_KERNELS=0`: by the runtime, one element a call, to
/// compare).
pub(crate) fn u64_kernels() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("MIMIC_U64_KERNELS").as_deref() != Ok("0"))
}

/// `v`, the value of `n`, as a `u64` when `n` gives one (a `[u64]`'s
/// element, a value wrapped to `u64`), which kernels hold as an `i64`.
fn unsigned_mark<'ctx>(n: &Node, v: V<'ctx>) -> V<'ctx> {
    match (n, v) {
        (Node::Leaf(_, El::Int(types::Ik::U64)) | Node::Narrow(El::Int(types::Ik::U64), _), V::I(x)) => V::N(x, types::Ik::U64),
        _ => v,
    }
}

/// Whether `n` gives a `u64` (a `[u64]`'s element, a value wrapped to
/// `u64`), held as an i64 of the same bits.
pub(crate) fn u64_node(n: &Node) -> bool {
    matches!(n, Node::Leaf(_, El::Int(types::Ik::U64)) | Node::Narrow(El::Int(types::Ik::U64), _))
}

/// The operations whose u64 version is not an i64's: division, the order,
/// `⌈ ⌊`, `>>`.
pub(crate) fn u64_op(op: BinOp) -> bool {
    use BinOp::*;
    matches!(op, Div | IntDiv | Mod | Lt | Le | Gt | Ge | Max | Min | Shr)
}

/// The fused computation of one element, given the loop index.
#[derive(Clone, Debug)]
pub(crate) enum Node {
    /// `⍳ n`: the index itself
    Index,
    /// `lo ‥ hi`: `lo + index` (slot holds lo)
    Offset(usize),
    /// a materialised vector read at the index (slot holds its data pointer)
    Leaf(usize, El),
    /// a list of records read at the index: the record, lent (slot holds
    /// the list's data pointer)
    LeafObj(usize),
    /// a list of records stored flat (MIM_RECS) read at the index: its
    /// fields copied into a record the thread lends (slot holds the fields'
    /// pointer; record type, fields of each)
    /// `direct`: the function only reads the record's fields, so it is
    /// given the fields where they are (the place a record's header would
    /// be before them), no record made
    LeafRecs(usize, usize, u64, bool),
    /// a scalar computed once before the loop (slot holds its value)
    Scalar(usize, Ty),
    /// a number written in the program: a constant inside the kernel, so
    /// LLVM can fold it (`i % 1000` becomes a multiply and a shift)
    ConstI(i64),
    ConstF(f64),
    Bin(BinOp, Box<Node>, Box<Node>),
    Un(UnOp, Box<Node>),
    /// `xs ¨ f` with a pure `f` on unboxed numbers: call the native `f` (by
    /// name) on the element, with captured values from slots; `depth`: `f`
    /// takes the native recursion depth too
    /// `heavy`: `f` can reach recursion, so one element may be a lot of
    /// work however few elements there are (see `timed_apply`).
    /// `msl`: the function for a GPU kernel (gpufn.rs), when there is one.
    /// `simd`: its vector version (simd.rs), when there is one.
    /// `split`: a version of `f` taking the row and column (`p div w`,
    /// `p % w`, `w` > 0 in the slot) as two more arguments (pending_split)
    /// `narrow`: a version of `f` in 16- or 32-bit machine code with the
    /// same result (narrow.rs), for a kernel writing bytes
    /// `total`: a truth value of a byte that cannot stop the program for
    /// any byte (it has a GPU version with nothing to guard), so it may be
    /// worked out for all 256 bytes ahead (`count` over bytes)
    /// `bytes`: its result proven 0 … 255 (range.rs), so a kernel writing
    /// bytes stores it without a check
    /// `range`: its result's range, when range.rs knows it (a reduction
    /// over it adds in 32 bits where that range allows, `node_range`)
    Apply { f: String, arg: Box<Node>, caps: Vec<usize>, pt: Ty, rt: Ty, depth: bool, heavy: bool, msl: Option<std::rc::Rc<super::gpufn::MslFn>>, simd: Option<(String, Vec<usize>)>, split: Option<(String, usize)>, narrow: Option<String>, total: bool, bytes: bool, range: Option<crate::range::Range> },
    /// `⌽ xs`: element `last - index` of the inner computation (slot: last)
    Rev(usize, Box<Node>),
    /// `xs ↑ n`, `xs ↓ n`: element `index + offset` (slot: offset)
    Shift(usize, Box<Node>),
    /// the second when the first (a truth value) holds, else the third: how
    /// `+/ (xs ⌿ mask)` reads, without building the filtered list
    Sel(Box<Node>, Box<Node>, Box<Node>),
    /// `⍉ y`: element `(index mod R) × C + index div R` of the inner
    /// computation (slots: y's rows R and columns C)
    Trans(usize, usize, Box<Node>),
    /// `+/ ×/ ⌈/ ⌊/` of each row of a matrix computation: row `index` of it
    /// (slot: its columns) reduced, in order (float: in f64)
    RowRed(Prim, usize, bool, Box<Node>),
    /// a value made f32 (rounded) or i32 (wrapped): kernels compute in f64
    /// and i64 and narrow where the type says so, which is exactly f32 and
    /// i32 arithmetic for + - × ÷ (and what the runtime does)
    Narrow(El, Box<Node>),
}

/// The slot of the row width when the map's function takes row and column
/// (Node::Apply's `split`) of the index itself.
fn split_of(n: &Node) -> Option<usize> {
    match n {
        Node::Apply { arg, split: Some((_, w)), .. } if matches!(**arg, Node::Index) => Some(*w),
        Node::Narrow(_, a) => split_of(a),
        _ => None,
    }
}

/// The fewest elements a block of a sum in 32 bits holds (`narrow_acc`).
const MIN_BLOCK: u64 = 1024;

/// The range of every element a kernel's computation gives, when known:
/// bytes, truth values, numbers written in the program, a map's function
/// whose range range.rs knows, and operators on these (`img × 2`, `out[i]
/// × (i % 251 + 1)`).
fn node_range(n: &Node) -> Option<crate::range::Range> {
    match n {
        Node::Leaf(_, El::U8) => Some((0, 255)),
        Node::Leaf(_, El::Bool) => Some((0, 1)),
        Node::ConstI(c) => Some((*c, *c)),
        Node::Bin(op, a, b) => crate::range::binary(*op, node_range(a), node_range(b)),
        Node::Un(UnOp::Neg, a) => {
            let (lo, hi) = node_range(a)?;
            Some((hi.checked_neg()?, lo.checked_neg()?))
        }
        Node::Apply { rt: Ty::Bool, .. } => Some((0, 1)),
        Node::Apply { range, .. } => *range,
        Node::Rev(_, a) | Node::Shift(_, a) => node_range(a),
        _ => None,
    }
}

/// Whether a map writing bytes computes only values proven 0 … 255
/// (`node_range`: a function's result range.rs knows, `xs ¨ (b => b & 15)`
/// over bytes, `(i + k) & 255`), so each is stored with no check.
fn bytes_proven(root: &Node, mode: Mode) -> bool {
    // (MIMIC_DEBUG_BREAK=bytes: every map writing bytes taken as proven, a
    // wrong decision on purpose, to show `--verify-opt` catches one)
    matches!(mode, Mode::Map(El::U8)) && (matches!(root, Node::Apply { bytes: true, .. }) || node_range(root).is_some_and(|(lo, hi)| lo >= 0 && hi <= 255) || mimic_ir::debug_break("bytes"))
}

/// Does the computation call a function that can reach recursion?
/// Does `e` loop over arrays (a map, a range, a scan, a loop word, a
/// matrix product)?
fn array_work(e: &Expr) -> bool {
    array_work_in(|f| e.walk(f))
}

fn array_work_in(walk: impl FnOnce(&mut dyn FnMut(&Expr))) -> bool {
    // a loop over a few elements the program states (`⍳ 5`, `0 ‥ 25`) is
    // small work: nbody's five bodies must stay inlined, not be shared out
    fn small(e: &Expr) -> bool {
        match &e.kind {
            ExprKind::Prim { prim: Prim::Iota, args } => matches!(args[0].kind, ExprKind::Int(n) if n <= 4096),
            ExprKind::Prim { prim: Prim::Range, args } => matches!((&args[0].kind, &args[1].kind), (ExprKind::Int(a), ExprKind::Int(b)) if b - a <= 4096),
            ExprKind::Array(xs) => xs.len() <= 4096,
            _ => false,
        }
    }
    let mut found = false;
    walk(&mut |x| match &x.kind {
        ExprKind::Prim { prim: Prim::Iota | Prim::Range, .. } if small(x) => {}
        ExprKind::Prim { prim: Prim::Each, args } if small(&args[0]) || matches!(&args[0].kind, ExprKind::Prim { prim: Prim::Each, args: a2 } if small(&a2[0])) => {}
        ExprKind::Prim { prim: Prim::Each | Prim::Iota | Prim::Range | Prim::Gather | Prim::Trail | Prim::Evolve | Prim::Settle | Prim::MatMul, .. } => found = true,
        _ => {}
    });
    found
}

/// Does `e` call a function (by a call, or `xs ¨ f` with `f` by name)?
fn calls(e: &Expr) -> bool {
    let mut found = false;
    e.walk(&mut |x| match &x.kind {
        ExprKind::Call { .. } => found = true,
        ExprKind::Prim { prim: Prim::Each, args } if matches!(args.get(1).map(|a| &a.kind), Some(ExprKind::Path(_))) => found = true,
        _ => {}
    });
    found
}

fn heavy(n: &Node) -> bool {
    match n {
        Node::Apply { heavy, arg, .. } => *heavy || self::heavy(arg),
        Node::Bin(_, a, b) => heavy(a) || heavy(b),
        Node::Un(_, a) | Node::Rev(_, a) | Node::Shift(_, a) | Node::Narrow(_, a) | Node::Trans(_, _, a) | Node::RowRed(_, _, _, a) => heavy(a),
        Node::Sel(c, a, b) => heavy(c) || heavy(a) || heavy(b),
        _ => false,
    }
}

/// Values computed before the loop and handed to the kernel.
#[derive(Default)]
pub(crate) struct Plan<'ctx> {
    slots: Vec<BasicValueEnum<'ctx>>,
    lens: Vec<IntValue<'ctx>>,
    temps: Vec<V<'ctx>>,
    /// each leaf's slot and length (a GPU kernel copies the leaves)
    leaf_lens: Vec<(usize, IntValue<'ctx>)>,
    /// variables already read as leaves: name, slot
    named: Vec<(String, usize)>,
    /// slots holding a captured list or record, by type: alive through
    /// the kernel, so its header may be read early (checks leave the loop)
    live: Vec<(usize, Ty)>,
}

/// What a reduction combines its elements with: a primitive's operation
/// (`+/ ×/ ⌈/ ⌊/`), or a bitwise operator's over integers (`xs ▷
/// gather(|)`, `gather((a, b) => a ^ b)`).
#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Red {
    Prim(Prim),
    Bits(BinOp),
}

#[derive(Clone, Copy, PartialEq)]
enum Mode {
    Map(El),
    Reduce(Red, bool), // operation, float accumulator
    /// running results: each chunk starts from its offset (slot after the grain)
    Scan(Prim, El),
}

/// Whether a fused `xs ⌿ mask` writes its mask out first and its kept
/// elements 64 at a time from it (`MIMIC_KEEP_BLOCKS=0`: counted, then
/// filled one element at a time, to compare).
fn keep_blocks() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("MIMIC_KEEP_BLOCKS").as_deref() != Ok("0"))
}

impl<'ctx> Cg<'ctx, '_> {
    pub(crate) fn lazy_expr(&self, name: &str) -> Option<&Expr> {
        // SAFETY: lazy expressions point into the Program's AST, which outlives codegen
        self.lazies.iter().rev().find(|(n, _)| n == name).map(|(_, e)| unsafe { &**e })
    }

    /// Whether `lhs op rhs` is one of the operations whose u64 version is
    /// not an i64's (division, the order, `⌈ ⌊`, `>>`) on u64 numbers: left
    /// to the runtime, which does them unsigned. (The fused kernels compute
    /// on i64s; every narrower type is exact in one.)
    pub(crate) fn u64_order(&self, op: BinOp, lhs: &Expr, rhs: &Expr) -> bool {
        use BinOp::*;
        let el_of = |t: Ty| match t {
            Ty::Arr(el, _) => (Ty::of_el(el), true),
            t => (t, false),
        };
        let ((x, xl), (y, yl)) = (el_of(self.ty_of(lhs)), el_of(self.ty_of(rhs)));
        types::num_join(x, xl, y, yl) == Ty::Int(types::Ik::U64) && matches!(op, Div | IntDiv | Mod | Lt | Le | Gt | Ge | Max | Min | Shr)
    }

    /// Is `e` an array expression this module can compute element by element?
    pub(crate) fn is_fae(&self, e: &Expr) -> bool {
        if num_el(self.ty_of(e)).is_none() {
            return false;
        }
        match &e.kind {
            ExprKind::Prim { prim: Prim::Iota, args } => self.ty_of(&args[0]) == Ty::I64,
            ExprKind::Prim { prim: Prim::Range, args } => self.ty_of(&args[0]) == Ty::I64 && self.ty_of(&args[1]) == Ty::I64,
            // (u64's division, order and `>>`: unsigned in the kernel, see
            // eval_node; before 0.4.8 the runtime's, one element a call)
            ExprKind::Binary { op, lhs, rhs } => (!self.u64_order(*op, lhs, rhs) || crate::fuse::u64_kernels()) && self.is_operand(lhs) && self.is_operand(rhs),
            ExprKind::Unary { expr, .. } => self.is_operand(expr),
            ExprKind::Path(p) => p.len() == 1 && self.lazy_expr(&p[0]).is_some(),
            ExprKind::Prim { prim: Prim::Each, args } => self.each_fusible(e, args),
            // reversed, taken or dropped: the same elements at other indices
            ExprKind::Prim { prim: Prim::Reverse, args } => args.len() == 1 && self.is_vec_operand(&args[0]),
            ExprKind::Prim { prim: Prim::Take | Prim::Drop, args } => args.len() == 2 && self.is_vec_operand(&args[0]) && self.ty_of(&args[1]) == Ty::I64,
            _ => false,
        }
    }

    /// A numeric vector, fusible or materialised.
    fn is_vec_operand(&self, x: &Expr) -> bool {
        self.is_fae(x) || index_el(self.ty_of(x)).is_some()
    }

    /// `xs ¨ f` computed element by element: `xs` a numeric array, `f` a pure
    /// lambda of one parameter (capturing only numbers and numeric arrays) or
    /// a pure named function, both on unboxed numbers.
    fn each_fusible(&self, e: &Expr, args: &[Expr]) -> bool {
        self.each_fusible_to(e, args, false)
    }

    /// `xs ¨ f` over numbers (or a fusible expression) where `f` makes a
    /// record: one pass that writes the records straight into the new list
    /// (no `⍳` list, no boxed call per element), in parallel.
    pub(crate) fn each_obj_fusible(&self, e: &Expr) -> bool {
        let ExprKind::Prim { prim: Prim::Each, args } = &e.kind else { return false };
        // (strings from anything it reads; from numbers or records by a
        // function that may be a lot of work, `⍳ 6 ¨ equalize`, the
        // runtime's each spreads them better: see heavy_text_each)
        // (and rows of numbers, each a list made for its element: a grid
        // `⍳ 9 ¨ (r => ⍳ 9 ¨ (c => …))`, its columns `⍳ 9 ¨ (c => g ¨ (row => row[c]))`)
        (matches!(self.ty_of(e), Ty::Arr(El::Obj(_) | El::Tup(_), _)) || self.ty_of(e) == Ty::Arr(El::Str, 0) || (num_rows(self.ty_of(e)) && self.few_rows(args)))
            // (rows of a screen keep their own path: reused when unchanged)
            && !self.screen_rows(self.ty_of(e))
            && args.len() == 2
            && (self.is_fae(&args[0]) || num_el(self.ty_of(&args[0])).is_some() || self.flat_list(self.ty_of(&args[0])) || self.obj_chain(&args[0]) || self.ty_of(&args[0]) == Ty::Arr(El::Str, 0) || self.rows_in(self.ty_of(&args[0])))
            && self.each_fusible_to(e, args, true)
    }

    /// `xs ¨ f` making text from anything but text, `f` maybe a lot of
    /// work per element (it reaches recursion or loops over arrays, as
    /// histeq's `⍳ 6 ¨ equalize`): such a map stays with the runtime's
    /// each, 15-18% faster there on all cores than as one fused loop. A
    /// light `f` (`⍳ n ¨ (k => words[k % 3])`) is the fused loop's.
    pub(crate) fn heavy_text_each(&mut self, e: &Expr) -> bool {
        let ExprKind::Prim { prim: Prim::Each, args } = &e.kind else { return false };
        let text = Ty::Arr(El::Str, 0);
        if args.len() != 2 || self.ty_of(e) != text || self.ty_of(&args[0]) == text {
            return false;
        }
        match &args[1].kind {
            ExprKind::Lambda { body, .. } => {
                let mut called = Vec::new();
                body.walk(&mut |x| {
                    if let Some(k) = self.cur_spec.as_ref().and_then(|s| s.calls.get(&id(x)).cloned()) {
                        called.push(k);
                    }
                });
                array_work(body) || self.reaches_heavy(called)
            }
            _ => match self.cur_spec.as_ref().and_then(|s| s.calls.get(&id(e)).cloned()) {
                Some(k) => self.reaches_heavy(vec![k]),
                None => true,
            },
        }
    }

    /// `⍳ k ¨ f` with `k` at most 16 when compiling: a few rows (a
    /// sudoku's 9). Many rows (`life`'s 300 of 300 cells) keep the
    /// runtime's map: as one loop with each row's own loop inlined into it,
    /// `life` measured 9-12% slower on Linux (no change on Windows or macOS).
    fn few_rows(&self, args: &[Expr]) -> bool {
        matches!(args.first().map(|a| &a.kind), Some(ExprKind::Prim { prim: Prim::Iota, args: ia })
            if ia.len() == 1 && self.range_of(&ia[0]).is_some_and(|(_, hi)| hi <= 16))
    }

    /// Whether `xs ¨ f`'s function may reach recursion (its calls, or
    /// itself when named).
    fn each_recurses(&mut self, e: &Expr) -> bool {
        let ExprKind::Prim { prim: Prim::Each, args } = &e.kind else { return true };
        let mut called = Vec::new();
        let at = if let ExprKind::Lambda { body, .. } = &args[1].kind { &**body } else { e };
        at.walk(&mut |x| {
            if let Some(k) = self.cur_spec.as_ref().and_then(|s| s.calls.get(&id(x)).cloned()) {
                called.push(k);
            }
        });
        self.reaches_heavy(called)
    }

    /// A list of lists whose rows are lists of numbers on the heap (each
    /// row lent to the element's function as it is).
    pub(crate) fn rows_in(&self, t: Ty) -> bool {
        matches!(t, Ty::Arr(El::Rows(id), _) if matches!(types::rows_of(id), Ty::Arr(El::I64 | El::F64 | El::U8 | El::Bool, 0)))
    }

    /// A list of flat records (each read into registers as it is used).
    pub(crate) fn flat_list(&self, t: Ty) -> bool {
        matches!(t, Ty::Arr(el @ El::Obj(_), _) if self.flat(Ty::of_el(el)).is_some())
    }

    /// `xs ¨ f` making flat records from numbers or flat records: inside a
    /// bigger fused loop each record stays in registers (`ps ¨ step ¨ step`
    /// is one pass, with no list of records in between).
    fn obj_chain(&self, x: &Expr) -> bool {
        let ExprKind::Prim { prim: Prim::Each, args } = &x.kind else { return false };
        self.flat_list(self.ty_of(x))
            && !self.screen_rows(self.ty_of(x))
            && args.len() == 2
            && (self.is_fae(&args[0]) || num_el(self.ty_of(&args[0])).is_some() || self.flat_list(self.ty_of(&args[0])) || self.obj_chain(&args[0]))
            && self.each_fusible_to(x, args, true)
    }

    /// (`records`: `f` may return a record)
    fn each_fusible_to(&self, e: &Expr, args: &[Expr], records: bool) -> bool {
        if args.len() != 2 || !(self.is_fae(&args[0]) || index_el(self.ty_of(&args[0])).is_some() || cplx_list(self.ty_of(&args[0])) || matches!(self.ty_of(&args[0]), Ty::Arr(El::Obj(_) | El::Str | El::Tup(_), _)) || self.rows_in(self.ty_of(&args[0]))) {
            return false;
        }
        if !self.purity.operand_is_pure(self.p, self.cur_mod, self.cur_fid, &args[1]) {
            return false;
        }
        let simple_num = |t: Ty| (t.is_unboxed() || matches!(t, Ty::F32 | Ty::I32 | Ty::Int(_))) && t != Ty::Unit;
        // (a string: a handle, as a record on the heap is; a row of a list
        // of lists too)
        let text = |t: Ty| t == Ty::Arr(El::Char, 0);
        let heap_row = |t: Ty| matches!(t, Ty::Arr(El::I64 | El::F64 | El::U8 | El::Bool, 0));
        // (a list of numbers made for each element: a row of a list of lists)
        let num_list = |t: Ty| matches!(t, Ty::Arr(El::I64 | El::F64 | El::U8 | El::Bool, _));
        let simple = |t: Ty| simple_num(t) || matches!(t, Ty::C64 | Ty::C128) || (records && (matches!(t, Ty::Obj(_) | Ty::Tup(_)) || text(t) || (num_rows(self.ty_of(e)) && num_list(t))));
        // a record on the heap (or a string) comes in lent, as a pointer; a
        // flat one is read into registers first
        let simple_in = |t: Ty| simple_num(t) || matches!(t, Ty::C64 | Ty::C128 | Ty::Obj(_) | Ty::Tup(_)) || text(t) || heap_row(t);
        match &args[1].kind {
            ExprKind::Lambda { params, body } => {
                let Some((pts, rt)) = self.cur_spec.as_ref().and_then(|s| s.lambdas.get(&id(&args[1])).cloned()) else { return false };
                params.len() == 1
                    && pts.len() == 1
                    && simple_in(pts[0])
                    && simple(rt)
                    // captured values reach the kernel as they are (numbers
                    // unboxed, anything else as a borrowed reference)
                    && self.captures(params, body).iter().all(|(_, t)| *t != Ty::Unit && *t != Ty::Never)
            }
            ExprKind::Path(path) => {
                let Ok(fid) = self.resolve_fn(path) else { return false };
                if !matches!(self.p.fns[fid].kind, FnKind::User(_)) {
                    return false;
                }
                let Some(k) = self.cur_spec.as_ref().and_then(|s| s.calls.get(&id(e)).cloned()) else { return false };
                let Ok(spec) = self.spec(&k) else { return false };
                spec.params.len() == 1 && simple_in(spec.params[0]) && simple(spec.ret)
            }
            _ => false,
        }
    }

    /// An operand of a fused operation: a fusible array, any numeric vector
    /// (read directly), or an unboxed scalar.
    fn is_operand(&self, x: &Expr) -> bool {
        self.is_fae(x) || index_el(self.ty_of(x)).is_some() || self.ty_of(x).is_unboxed() || self.ty_of(x).int_k().is_some()
    }

    /// `zs ¨ f` making complex numbers (`zs ¨ (z => z * z + c)`, from
    /// complex numbers or from numbers): one loop, each element's two parts
    /// stored side by side, as other maps (cplx_el). A map from complex
    /// numbers to numbers (`zs ¨ (z => math::abs(z))`) is any fused map's.
    pub(crate) fn cplx_map(&self, e: &Expr) -> bool {
        let ExprKind::Prim { prim: Prim::Each, args } = &e.kind else { return false };
        cplx_maps() && cplx_list(self.ty_of(e)) && self.each_fusible_to(e, args, false)
    }

    /// Worth fusing: an operation over arrays (a lone `⍳ n` or variable is not).
    pub(crate) fn fusible_root(&self, e: &Expr) -> bool {
        match &e.kind {
            ExprKind::Binary { .. } | ExprKind::Unary { .. } | ExprKind::Prim { prim: Prim::Each, .. } => self.is_fae(e),
            // `⌽ (xs × 2)`: one pass; `⌽ xs` alone is a plain copy (the runtime's)
            ExprKind::Prim { prim: Prim::Reverse | Prim::Take | Prim::Drop, args } => self.is_fae(e) && self.is_fae(&args[0]) && !matches!(args[0].kind, ExprKind::Path(_)),
            _ => false,
        }
    }

    /// Evaluate the parts of a fusible expression that are computed once
    /// (leaves and scalars), producing the per-element computation.
    /// `⍳ m ¨ (p => …)` whose lambda divides its index by a captured
    /// number (`p div w`, `p % w`, `w` not `mut`): the capture divided by
    /// most often. The element's row and column then come from two loops
    /// (a division per row, not per element), as C's nested loops do.
    fn split_divisor(&self, xs: &Expr, params: &[String], body: &Expr, caps: &[(String, Ty)]) -> Option<usize> {
        if params.len() != 1 || !matches!(&xs.kind, ExprKind::Prim { prim: Prim::Iota, args } if args.len() == 1) {
            return None;
        }
        let mut uses = vec![0usize; caps.len()];
        body.walk(&mut |x| {
            if let ExprKind::Binary { op: BinOp::IntDiv | BinOp::Mod, lhs, rhs } = &x.kind
                && let (ExprKind::Path(a), ExprKind::Path(w)) = (&lhs.kind, &rhs.kind)
                && a.len() == 1
                && w.len() == 1
                && a[0] == params[0]
                && let Some(k) = caps.iter().position(|(n, t)| *n == w[0] && *t == Ty::I64)
                && self.lookup(&w[0]).is_some_and(|l| !l.mutable)
            {
                uses[k] += 1;
            }
        });
        let k = (0..caps.len()).max_by_key(|k| uses[*k])?;
        (uses[k] > 0).then_some(k)
    }

    fn build(&mut self, e: &Expr, plan: &mut Plan<'ctx>) -> R<Node> {
        // a chars variable that is its text, mapped or taken from: the list
        // its bytes give, a leaf (chars.rs; no list of its letters made)
        if matches!(&self.dual, Some((_, crate::chars::Dual::View)))
            && matches!(&e.kind, ExprKind::Prim { prim: Prim::Each | Prim::Take | Prim::Drop, .. })
            && let Some(v) = self.chars_view_prim(e, self.ty_of(e))?
        {
            return match self.ty_of(e) {
                Ty::Arr(el @ (El::I64 | El::F64), _) => self.leaf(v, el, plan),
                _ => {
                    let (len, data) = self.vec_header(v, El::Str)?;
                    plan.lens.push(len);
                    plan.slots.push(data);
                    plan.temps.push(v);
                    Ok(Node::LeafObj(plan.slots.len() - 1))
                }
            };
        }
        if let ExprKind::Path(p) = &e.kind
            && let Some(inner) = self.lazy_expr(&p[0])
        {
            let inner: *const Expr = inner;
            // SAFETY: as in lazy_expr
            return self.build(unsafe { &*inner }, plan);
        }
        match &e.kind {
            ExprKind::Prim { prim: Prim::Iota, args } => {
                let n = self.expr(&args[0])?;
                let n = self.to_i64(n)?;
                // (as ⍳ itself: a negative count stops the program, where a
                // fused loop over it made a list of that length: a crash)
                self.iota_count_check(n)?;
                plan.lens.push(n);
                Ok(Node::Index)
            }
            ExprKind::Prim { prim: Prim::Range, args } => {
                let lo = self.expr(&args[0])?;
                let lo = self.to_i64(lo)?;
                let hi = self.expr(&args[1])?;
                let hi = self.to_i64(hi)?;
                let d = self.b.build_int_sub(hi, lo, "").s()?;
                let neg = self.b.build_int_compare(IntPredicate::SLT, d, self.ctx.i64_type().const_zero(), "").s()?;
                let len = self.b.build_select(neg, self.ctx.i64_type().const_zero(), d, "").s()?.into_int_value();
                plan.lens.push(len);
                plan.slots.push(lo.into());
                Ok(Node::Offset(plan.slots.len() - 1))
            }
            ExprKind::Binary { op, lhs, rhs } => {
                let a = self.operand(lhs, plan)?;
                let b = self.operand(rhs, plan)?;
                // f32 (i32) arithmetic: its operands made f32 (i32) first
                // (`xs * 0.1` multiplies by the f32 nearest 0.1; `xs > 0.1`
                // compares with it), then the result, unless a truth value
                let (tl, tr) = (self.ty_of(lhs), self.ty_of(rhs));
                let el_of = |t: Ty| match t {
                    Ty::Arr(el, _) => (Ty::of_el(el), true),
                    t => (t, false),
                };
                let ((x, xl), (y, yl)) = (el_of(tl), el_of(tr));
                let joint = types::num_join(x, xl, y, yl);
                if joint == Ty::F32 || joint.int_k().is_some() {
                    let el = joint.el();
                    let (a, b) = (Node::Narrow(el, Box::new(a)), Node::Narrow(el, Box::new(b)));
                    let bin = Node::Bin(*op, Box::new(a), Box::new(b));
                    return Ok(if num_el(self.ty_of(e)) == Some(el) { Node::Narrow(el, Box::new(bin)) } else { bin });
                }
                Ok(Node::Bin(*op, Box::new(a), Box::new(b)))
            }
            ExprKind::Unary { op, expr } => {
                let a = Node::Un(*op, Box::new(self.operand(expr, plan)?));
                if let Some(el @ (El::F32 | El::I32 | El::Int(_))) = num_el(self.ty_of(e)) {
                    return Ok(Node::Narrow(el, Box::new(a)));
                }
                Ok(a)
            }
            ExprKind::Prim { prim: Prim::Each, args } => {
                let arg = Box::new(self.operand(&args[0], plan)?);
                match &args[1].kind {
                    ExprKind::Lambda { params, body } => {
                        let mut caps = self.captures(params, body);
                        // `lo ‥ hi ¨ (i => …)`: the variables of `lo` and `hi`
                        // (numbers, not `mut`) captured too, so the lambda knows
                        // `i`'s range and checks `xs[i]`, `ys[k - i]` once,
                        // before its loop (range.rs)
                        let range_caps = match &args[0].kind {
                            ExprKind::Prim { prim: Prim::Range, args: ra } if ra.len() == 2 && ra.iter().all(|a| self.ty_of(a) == Ty::I64) && params.len() == 1 => {
                                let mut names = Vec::new();
                                let mut ok = true;
                                for a in ra {
                                    a.walk(&mut |x| match &x.kind {
                                        ExprKind::Path(p) if p.len() == 1 => match self.lookup(&p[0]) {
                                            Some(l) if !l.mutable && l.ty == Ty::I64 => {
                                                if !names.contains(&p[0]) {
                                                    names.push(p[0].clone());
                                                }
                                            }
                                            _ => ok = false,
                                        },
                                        ExprKind::Path(_) | ExprKind::Call { .. } | ExprKind::Lambda { .. } | ExprKind::Index { .. } => ok = false,
                                        _ => {}
                                    });
                                }
                                ok.then_some(names)
                            }
                            _ => None,
                        };
                        if let Some(names) = &range_caps {
                            for n in names {
                                if *n != params[0] && !caps.iter().any(|(c, _)| c == n) {
                                    caps.push((n.clone(), Ty::I64));
                                }
                            }
                        }
                        let mut slots = Vec::new();
                        for (name, t) in &caps {
                            let l = self.lookup(name).ok_or("internal compiler error: captured variable")?;
                            let (slot, lt) = (l.slot, l.ty);
                            let v = self.b.build_load(self.repr(lt), slot, name).s()?;
                            plan.slots.push(v);
                            slots.push(plan.slots.len() - 1);
                            plan.live.push((plan.slots.len() - 1, lt));
                            let _ = t;
                        }
                        let mut called = Vec::new();
                        body.walk(&mut |x| {
                            if let Some(k) = self.cur_spec.as_ref().and_then(|s| s.calls.get(&id(x)).cloned()) {
                                called.push(k);
                            }
                        });
                        let heavy = array_work(body) || self.reaches_heavy(called);
                        // `⍳ (≢ xs) ¨ (c => …)`, `xs` not `mut`: `c` is below its length
                        self.pending_below = match &args[0].kind {
                            ExprKind::Prim { prim: Prim::Iota, args: ia } => match &ia[0].kind {
                                ExprKind::Prim { prim: Prim::Len, args: la } => match &la[0].kind {
                                    // (not a chars variable that may be its text)
                                    ExprKind::Path(p) if p.len() == 1 && self.lookup(&p[0]).is_some_and(|l| !l.mutable) && !matches!(&self.dual, Some((n, d)) if *n == p[0] && *d != crate::chars::Dual::List) => Some((p[0].clone(), false)),
                                    _ => None,
                                },
                                _ => None,
                            },
                            _ => None,
                        };
                        // `⍳ n ¨ (c => …)`: `c` is in 0 … n - 1, `n` (its
                        // variables not `mut`) recomputed in the lambda
                        // from its captures, for runtime ranges (range.rs)
                        // a few steps (`⍳ 5`) unroll, their checks folded:
                        // a check made once would only double the code
                        self.rt_skip = matches!(&args[0].kind, ExprKind::Prim { prim: Prim::Iota, args: ia }
                            if ia.len() == 1 && self.range_of(&ia[0]).is_some_and(|(_, hi)| hi <= 16));
                        let fixed = |e: &Expr| {
                            let mut fixed = true;
                            e.walk(&mut |x| {
                                if let ExprKind::Path(p) = &x.kind
                                    && p.len() == 1
                                    && self.lookup(&p[0]).is_some_and(|l| l.mutable)
                                {
                                    fixed = false;
                                }
                            });
                            fixed
                        };
                        self.pending_iota = match &args[0].kind {
                            ExprKind::Prim { prim: Prim::Iota, args: ia } if ia.len() == 1 && self.ty_of(&ia[0]) == Ty::I64 => fixed(&ia[0]).then(|| (None, ia[0].clone())),
                            // `lo ‥ hi ¨ (i => …)`: `i` in lo … hi - 1, the
                            // variables of `lo` and `hi` captured for it
                            ExprKind::Prim { prim: Prim::Range, args: ra } if ra.len() == 2 && range_caps.is_some() => Some((Some(ra[0].clone()), ra[1].clone())),
                            _ => None,
                        };
                        // its kind checked here, once, when it is a vector of numbers
                        if let Some((l, kinded)) = self.pending_below.as_mut() {
                            let k = caps.iter().position(|(n, _)| n == l);
                            let el = k.and_then(|k| index_el(caps[k].1));
                            if let (Some(k), Some(el)) = (k, el) {
                                let p = plan.slots[slots[k]];
                                if p.is_pointer_value() {
                                    let p = p.into_pointer_value();
                                    *kinded = true;
                                    self.kind_check_once(p, el)?;
                                }
                            }
                        }
                        let again = (self.pending_below.clone(), self.pending_iota.clone(), self.rt_skip);
                        let made = self.lambda_fn_with(&args[1], &caps);
                        self.pending_iota = None;
                        self.rt_skip = false;
                        let (f, pts, rt) = made?;
                        // making records stored flat: a version writing
                        // each record into its place (`lambda_into`)
                        if self.recs_out == Some(id(e))
                            && let Ty::Arr(El::Obj(oid), _) = self.ty_of(e)
                            && self.recs_fields(types::obj_tid(oid)).is_some()
                            && let Some(g) = self.lambda_into(&args[1], &caps, types::obj_tid(oid))?
                        {
                            self.recs_into_fn = Some((f.get_name().to_str().unwrap().to_string(), g.get_name().to_str().unwrap().to_string()));
                        }
                        // SIMD across elements for work that loops (`mandelbrot`'s
                        // escape, 51% slower as rows and columns)
                        let lanes = if self.opt_level >= 2 && heavy { self.simd_lambda(&args[1], &caps) } else { None };
                        // rows and columns: a second version taking them
                        let split = match self.split_divisor(&args[0], params, body, &caps) {
                            Some(k) if self.opt_level >= 2 && lanes.is_none() => {
                                (self.pending_below, self.pending_iota, self.rt_skip) = again;
                                self.pending_split = Some(caps[k].0.clone());
                                let made = self.lambda_fn_with(&args[1], &caps);
                                (self.pending_iota, self.rt_skip, self.pending_split) = (None, false, None);
                                let f2 = made?.0;
                                (f2.count_params() as usize == caps.len() + 3).then(|| (f2.get_name().to_str().unwrap().to_string(), slots[k]))
                            }
                            _ => None,
                        };
                        let msl = self.gpu_wanted().then(|| self.msl_lambda(&args[1], &caps)).flatten().map(std::rc::Rc::new);
                        let total = matches!(*arg, Node::Leaf(_, El::U8))
                            && rt == Ty::Bool
                            && match &msl {
                                Some(m) => m.guards.is_empty(),
                                None => self.msl_lambda(&args[1], &caps).is_some_and(|m| m.guards.is_empty()),
                            };
                        // (the captures it divides by: as slots)
                        let lanes = if lanes.is_none() && self.opt_level >= 2 && split.is_none() { self.simd_lambda(&args[1], &caps) } else { lanes };
                        let simd = lanes.map(|(f, g)| (f.get_name().to_str().unwrap().to_string(), g.iter().map(|k| slots[*k]).collect()));
                        if simd.is_some() {
                            self.note(args[1].span, "simd", format!("SIMD across elements: the function runs on {} elements at once (vector instructions)", crate::simd::lanes()));
                        }
                        // in 16- or 32-bit machine code, over `⍳ n` with n's
                        // range known, or over bytes
                        let narrow_param = match &args[0].kind {
                            _ if heavy || self.opt_level < 2 => None,
                            ExprKind::Prim { prim: Prim::Iota, args: ia } => match self.range_of(&ia[0]) {
                                Some((_, hi)) if hi >= 1 && hi <= i32::MAX as i64 => Some((0, hi - 1)),
                                _ => None,
                            },
                            _ if matches!(*arg, Node::Leaf(_, El::U8)) => Some((0, 255)),
                            _ => None,
                        };
                        let narrow = narrow_param.and_then(|r| self.narrow_lambda(&args[1], &caps, r, f)).map(|g| g.get_name().to_str().unwrap().to_string());
                        // its result's range: a byte map's check left out
                        // (over bytes: its parameter a byte)
                        let param = match &args[0].kind {
                            ExprKind::Prim { prim: Prim::Iota, args: ia } => self.range_of(&ia[0]).filter(|r| r.1 >= 1).map(|(_, hi)| (0, hi - 1)),
                            _ if matches!(*arg, Node::Leaf(_, El::U8)) => Some((0, 255)),
                            _ => None,
                        };
                        let range = if rt == Ty::I64 { self.lambda_range(&args[1], &caps, param) } else { None };
                        let bytes = range.is_some_and(|(lo, hi)| lo >= 0 && hi <= 255);
                        // (records stored flat, of which it only reads fields:
                        // read where they are)
                        let arg = match *arg {
                            Node::LeafRecs(s, tid, nf, false) if fields_only(&params[0], body) => Box::new(Node::LeafRecs(s, tid, nf, true)),
                            a => Box::new(a),
                        };
                        Ok(Node::Apply { f: f.get_name().to_str().unwrap().to_string(), arg, caps: slots, pt: pts[0], rt, depth: false, heavy, msl, simd, split, narrow, total, bytes, range })
                    }
                    ExprKind::Path(path) => {
                        let fid = self.resolve_fn(path)?;
                        let k = self.cur_spec.as_ref().and_then(|s| s.calls.get(&id(e)).cloned()).ok_or("internal compiler error: untyped ¨ callback")?;
                        let kind = if self.plan.entered.contains(&fid) { Kind::Native } else { Kind::Plain };
                        let f = self.request(&k, kind)?;
                        let spec = self.spec(&k)?;
                        let heavy = self.reaches_heavy(vec![k.clone()]);
                        let msl = self.gpu_wanted().then(|| self.msl_named(&k)).flatten().map(std::rc::Rc::new);
                        let simd = if self.opt_level >= 2 { self.simd_named(&k, 0).map(|f| (f.get_name().to_str().unwrap().to_string(), Vec::new())) } else { None };
                        if simd.is_some() {
                            self.note(args[1].span, "simd", format!("SIMD across elements: the function runs on {} elements at once (vector instructions)", crate::simd::lanes()));
                        }
                        Ok(Node::Apply { f: f.get_name().to_str().unwrap().to_string(), arg, caps: vec![], pt: spec.params[0], rt: spec.ret, depth: kind == Kind::Native, heavy, msl, simd, split: None, narrow: None, total: false, bytes: false, range: None })
                    }
                    _ => Err("internal compiler error: not a fusible ¨".into()),
                }
            }
            ExprKind::Prim { prim: p @ (Prim::Reverse | Prim::Take | Prim::Drop), args } => {
                // the inner computation has a length of its own
                let mark = plan.lens.len();
                let inner = self.operand(&args[0], plan)?;
                let inner_lens: Vec<IntValue<'ctx>> = plan.lens.drain(mark..).collect();
                let n = self.common_len(&inner_lens)?;
                let i64t = self.ctx.i64_type();
                let zero = i64t.const_zero();
                if *p == Prim::Reverse {
                    let last = self.b.build_int_sub(n, i64t.const_int(1, false), "last").s()?;
                    plan.lens.push(n);
                    plan.slots.push(last.into());
                    return Ok(Node::Rev(plan.slots.len() - 1, Box::new(inner)));
                }
                // as the runtime: |count| clamped to the length; a negative
                // count takes (drops) from the end
                let c = self.expr(&args[1])?;
                let c = self.to_i64(c)?;
                // (the smallest i64 has no absolute value: stopped, as the
                // runtime stops it)
                if c.get_sign_extended_constant().is_none_or(|v| v == i64::MIN) {
                    let min = self.b.build_int_compare(IntPredicate::EQ, c, i64t.const_int(i64::MIN as u64, false), "").s()?;
                    self.panic_if(min, mimic_ir::COUNT_MIN)?;
                }
                let neg = self.b.build_int_compare(IntPredicate::SLT, c, zero, "").s()?;
                let mc = self.b.build_int_neg(c, "").s()?;
                let k = self.b.build_select(neg, mc, c, "").s()?.into_int_value();
                let big = self.b.build_int_compare(IntPredicate::SGT, k, n, "").s()?;
                let k = self.b.build_select(big, n, k, "k").s()?.into_int_value();
                let rest = self.b.build_int_sub(n, k, "").s()?;
                let (len, off) = if *p == Prim::Take {
                    (k, self.b.build_select(neg, rest, zero, "").s()?.into_int_value())
                } else {
                    (rest, self.b.build_select(neg, zero, k, "").s()?.into_int_value())
                };
                plan.lens.push(len);
                plan.slots.push(off.into());
                Ok(Node::Shift(plan.slots.len() - 1, Box::new(inner)))
            }
            _ => Err("internal compiler error: not a fusible expression".into()),
        }
    }

    fn operand(&mut self, x: &Expr, plan: &mut Plan<'ctx>) -> R<Node> {
        if self.is_fae(x) {
            return self.build(x, plan);
        }
        match &x.kind {
            ExprKind::Int(v) if self.ty_of(x) == Ty::I64 => return Ok(Node::ConstI(*v)),
            ExprKind::Float(v) if self.ty_of(x) == Ty::F64 => return Ok(Node::ConstF(*v)),
            // f32 and i32 numbers written in the program: already rounded
            // (wrapped), so constants too
            ExprKind::Float(v) if self.ty_of(x) == Ty::F32 => return Ok(Node::ConstF(*v as f32 as f64)),
            ExprKind::Int(v) if self.ty_of(x) == Ty::F32 => return Ok(Node::ConstF(*v as f64 as f32 as f64)),
            ExprKind::Int(v) if let Some(k) = self.ty_of(x).int_k() => return Ok(Node::ConstI(k.wrap(*v))),
            _ => {}
        }
        if self.obj_chain(x) {
            return self.build(x, plan);
        }
        let t = self.ty_of(x);
        // a variable holding records stored flat: read where it is (no list
        // of records made from it)
        if let ExprKind::Path(p) = &x.kind
            && p.len() == 1
            && let Some((slot, owned)) = self.lookup(&p[0]).map(|l| (l.slot, l.owned))
            && let Some(tid) = self.recs_slots.get(&slot).copied()
            && let Some(nf) = self.recs_fields(tid)
        {
            let v = self.b.build_load(self.ptr, slot, &p[0]).s()?.into_pointer_value();
            let hdr = self.val_ty();
            let len = self.b.build_load(self.ctx.i64_type(), self.b.build_struct_gep(hdr, v, 3, "").s()?, "len").s()?.into_int_value();
            let n = self.b.build_int_unsigned_div(len, self.ctx.i64_type().const_int(nf, false), "").s()?;
            let data = self.data_of(V::P(v, false))?;
            plan.lens.push(n);
            plan.slots.push(data);
            // (its last use, moving it here: let go after the loop)
            if owned && self.move_at.contains(&id(x)) {
                plan.temps.push(V::P(v, true));
                self.b.build_store(slot, self.ptr.const_null()).s()?;
            }
            return Ok(Node::LeafRecs(plan.slots.len() - 1, tid, nf, false));
        }
        if let Ty::Arr(el @ (El::Obj(_) | El::Str | El::Tup(_) | El::Rows(_)), _) = t
            && (!matches!(el, El::Rows(_)) || self.rows_in(t))
        {
            let v = self.expr(x)?;
            let v = self.boxed(v)?;
            let (len, data) = self.vec_header(v, el)?;
            plan.lens.push(len);
            plan.slots.push(data);
            plan.temps.push(v);
            return Ok(Node::LeafObj(plan.slots.len() - 1));
        }
        // a list of complex numbers (`zs ¨ f`, cplx_map)
        if let Ty::Arr(el @ (El::C64 | El::C128), _) = t {
            let v = self.expr(x)?;
            return self.leaf(v, el, plan);
        }
        if let Some(el) = index_el(t) {
            // a variable read again: the same leaf
            let name = match &x.kind {
                ExprKind::Path(p) if p.len() == 1 && self.lookup(&p[0]).is_some() => Some(p[0].clone()),
                _ => None,
            };
            if let Some(n) = &name
                && let Some((_, s)) = plan.named.iter().find(|(m, _)| m == n)
            {
                // (its length again: ⌽ ↑ ↓ collect the lengths inside them)
                let s = *s;
                let len = plan.leaf_lens.iter().find(|(t, _)| *t == s).map(|(_, l)| *l).ok_or("internal compiler error: a leaf without a length")?;
                plan.lens.push(len);
                return Ok(Node::Leaf(s, el));
            }
            if matches!(el, El::I64 | El::F64)
                && let Some(arg) = self.sort_call_arg(x)
            {
                return self.sorted_leaf(arg, el, plan);
            }
            let v = self.expr(x)?;
            let node = self.leaf(v, el, plan)?;
            if let (Some(n), Node::Leaf(s, _)) = (name, &node) {
                plan.named.push((n, *s));
            }
            return Ok(node);
        }
        let v = self.expr(x)?;
        let v = self.as_ty(v, t, "operand")?;
        plan.slots.push(self.basic(v));
        Ok(Node::Scalar(plan.slots.len() - 1, t))
    }

    /// `sort(xs)` read at the index (`all(sort(cells) == ⍳ 9 + 1)`): up to
    /// 64 numbers are copied to the stack and sorted there, as sort() orders
    /// them; no sorted list is allocated. More, or anything not a plain
    /// vector of the element type: the runtime's sort, read as a list.
    fn sorted_leaf(&mut self, arg: &Expr, el: El, plan: &mut Plan<'ctx>) -> R<Node> {
        const CAP: u64 = 64;
        let (i32t, i64t) = (self.ctx.i32_type(), self.ctx.i64_type());
        let hdr = self.ctx.struct_type(&[i64t.into(), i32t.into(), i32t.into(), i64t.into(), self.ptr.into()], false);
        let v = self.expr(arg)?;
        let v = self.boxed(v)?;
        let p = self.basic(v).into_pointer_value();
        let load = |cg: &Self, k: u32, t: BasicTypeEnum<'ctx>| -> R<BasicValueEnum<'ctx>> {
            let fp = cg.b.build_struct_gep(hdr, p, k, "").s()?;
            let v = cg.b.build_load(t, fp, "").s()?;
            cg.tbaa(v, "header")?;
            Ok(v)
        };
        let dtype = load(self, 1, i32t.into())?.into_int_value();
        let rank = load(self, 2, i32t.into())?.into_int_value();
        let len = load(self, 3, i64t.into())?.into_int_value();
        let ok_t = self.b.build_int_compare(IntPredicate::EQ, dtype, i32t.const_int(dtype_of(el) as u64, false), "").s()?;
        let ok_r = self.b.build_int_compare(IntPredicate::EQ, rank, i32t.const_int(1, false), "").s()?;
        let few = self.b.build_int_compare(IntPredicate::ULE, len, i64t.const_int(CAP, false), "").s()?;
        let ok = self.b.build_and(self.b.build_and(ok_t, ok_r, "").s()?, few, "").s()?;
        let f = self.cur_fn.unwrap();
        let fast = self.ctx.append_basic_block(f, "sort_stack");
        let slow = self.ctx.append_basic_block(f, "sort_heap");
        let join = self.ctx.append_basic_block(f, "sort_done");
        self.b.build_conditional_branch(ok, fast, slow).s()?;
        // on the stack
        self.b.position_at_end(fast);
        let buf = self.entry_alloca_ty(self.el_ty(el).array_type(CAP as u32).into(), "sort_buf")?;
        // (the elements follow the header)
        let dp = unsafe { self.b.build_in_bounds_gep(self.val_ty(), p, &[i32t.const_int(1, false)], "").s()? };
        let bytes = self.b.build_left_shift(len, i64t.const_int(3, false), "").s()?;
        self.b.build_memcpy(buf, 8, dp, 8, bytes).map_err(|e| e.to_string())?;
        let small = self.rt(if el == El::F64 { "mim_sort_f64_small" } else { "mim_sort_i64_small" });
        self.b.build_call(small, &[buf.into(), len.into()], "").s()?;
        let fast_end = self.b.get_insert_block().unwrap();
        self.b.build_unconditional_branch(join).s()?;
        // by the runtime
        self.b.position_at_end(slow);
        let r = self.call_rt_ptr("mim_std_sort", &[p.into()])?;
        let (rlen, rdata) = self.vec_header(r, el)?;
        let rp = self.basic(r).into_pointer_value();
        let slow_end = self.b.get_insert_block().unwrap();
        self.b.build_unconditional_branch(join).s()?;
        self.b.position_at_end(join);
        let n = self.b.build_phi(i64t, "sorted_len").s()?;
        n.add_incoming(&[(&len, fast_end), (&rlen, slow_end)]);
        let data = self.b.build_phi(self.ptr, "sorted").s()?;
        data.add_incoming(&[(&buf, fast_end), (&rdata.into_pointer_value(), slow_end)]);
        let owned = self.b.build_phi(self.ptr, "sorted_list").s()?;
        owned.add_incoming(&[(&self.ptr.const_null(), fast_end), (&rp, slow_end)]);
        self.drop_tmp(v)?;
        let n = n.as_basic_value().into_int_value();
        plan.lens.push(n);
        plan.slots.push(data.as_basic_value());
        plan.temps.push(V::P(owned.as_basic_value().into_pointer_value(), true));
        plan.leaf_lens.push((plan.slots.len() - 1, n));
        Ok(Node::Leaf(plan.slots.len() - 1, el))
    }

    /// A numeric list read at the index.
    fn leaf(&mut self, v: V<'ctx>, el: El, plan: &mut Plan<'ctx>) -> R<Node> {
        // a list in registers: the loop reads a stack copy of it
        if let V::A(a, _) = v {
            let at = a.get_type();
            let tmp = self.entry_alloca_ty(at.into(), "leaf")?;
            self.b.build_store(tmp, a).s()?;
            let len = self.ctx.i64_type().const_int(at.len() as u64, false);
            plan.lens.push(len);
            plan.slots.push(tmp.into());
            plan.leaf_lens.push((plan.slots.len() - 1, len));
            return Ok(Node::Leaf(plan.slots.len() - 1, el));
        }
        let v = self.boxed(v)?;
        let (len, data) = self.vec_header(v, el)?;
        plan.lens.push(len);
        plan.slots.push(data);
        plan.temps.push(v);
        plan.leaf_lens.push((plan.slots.len() - 1, len));
        Ok(Node::Leaf(plan.slots.len() - 1, el))
    }

    /// The common length of every array in the expression (panics on mismatch).
    fn plan_len(&self, plan: &Plan<'ctx>) -> R<IntValue<'ctx>> {
        self.common_len(&plan.lens)
    }

    /// A length written in the program (`⍳ 25`) is the one taken, the
    /// others checked against it: `g × (⍳ 25 ¨ f) ▷ +/` with `g` a list held
    /// in a variable is then a loop of 25 steps known when compiling, which
    /// LLVM writes out (`inline_loop`), not one as long as `g` turns out.
    fn common_len(&self, lens: &[IntValue<'ctx>]) -> R<IntValue<'ctx>> {
        let n = *lens.iter().find(|l| l.get_zero_extended_constant().is_some()).or(lens.first()).ok_or("internal compiler error: a fused expression without arrays")?;
        for l in lens.iter().filter(|l| **l != n) {
            let ne = self.b.build_int_compare(IntPredicate::NE, n, *l, "").s()?;
            self.panic_if(ne, "length mismatch between arrays in an elementwise operation")?;
        }
        Ok(n)
    }

    /// Store the plan's slots into a stack array the kernel reads (8 bytes each).
    fn pack_ctx(&self, plan: &Plan<'ctx>, extra: &[BasicValueEnum<'ctx>]) -> R<PointerValue<'ctx>> {
        let n = (plan.slots.len() + extra.len()) as u32;
        let ty = self.ctx.i64_type().array_type(n.max(1));
        let ctx = self.entry_array_of(ty)?;
        let i64t = self.ctx.i64_type();
        for (i, v) in plan.slots.iter().chain(extra.iter()).enumerate() {
            let slot = unsafe { self.b.build_in_bounds_gep(ty, ctx, &[i64t.const_zero(), i64t.const_int(i as u64, false)], "").s()? };
            let v = if v.is_int_value() && v.into_int_value().get_type().get_bit_width() == 1 {
                self.b.build_int_z_extend(v.into_int_value(), i64t, "").s()?.into()
            } else if v.get_type().is_struct_type() || v.get_type().is_array_type() {
                // a list or record kept in registers is wider than a slot:
                // it goes to the stack, the slot holds its address (it was
                // stored over the next slots, and the kernel read garbage)
                let at = self.entry_alloca_ty(v.get_type(), "kctx_value")?;
                self.b.build_store(at, *v).s()?;
                at.into()
            } else {
                *v
            };
            self.b.build_store(slot, v).s()?;
        }
        Ok(ctx)
    }

    fn entry_array_of(&self, ty: inkwell::types::ArrayType<'ctx>) -> R<PointerValue<'ctx>> {
        let f = self.cur_fn.unwrap();
        let entry = f.get_first_basic_block().unwrap();
        let tmp = self.ctx.create_builder();
        match entry.get_first_instruction() {
            Some(i) => tmp.position_before(&i),
            None => tmp.position_at_end(entry),
        }
        let a = tmp.build_alloca(ty, "kctx").s()?;
        self.to_generic(&tmp, a)
    }

    /// The per-element value inside a kernel.
    fn eval_node(&self, n: &Node, i: IntValue<'ctx>, slots: &[BasicValueEnum<'ctx>]) -> R<V<'ctx>> {
        Ok(match n {
            Node::Index => V::I(i),
            Node::Offset(s) => V::I(self.b.build_int_add(slots[*s].into_int_value(), i, "").s()?),
            Node::Leaf(s, el) => {
                let base = slots[*s].into_pointer_value();
                match el {
                    // a complex number: its two parts, side by side
                    El::C128 | El::C64 => {
                        let t = if *el == El::C64 { self.ctx.f32_type() } else { self.ctx.f64_type() };
                        let k = self.b.build_int_nuw_mul(i, self.ctx.i64_type().const_int(2, false), "").s()?;
                        let mut parts = Vec::new();
                        for d in 0..2u64 {
                            let at = self.b.build_int_nuw_add(k, self.ctx.i64_type().const_int(d, false), "").s()?;
                            let p = unsafe { self.b.build_in_bounds_gep(t, base, &[at], "").s()? };
                            let x = self.b.build_load(t, p, "").s()?;
                            self.tbaa(x, "elem")?;
                            let x = x.into_float_value();
                            parts.push(if *el == El::C64 { self.b.build_float_ext(x, self.ctx.f64_type(), "").s()? } else { x });
                        }
                        self.cplx_make(parts[0], parts[1], *el == El::C64)?
                    }
                    // 4-byte numbers, widened for the computation
                    El::F32 => {
                        let p = unsafe { self.b.build_in_bounds_gep(self.ctx.f32_type(), base, &[i], "").s()? };
                        let x = self.b.build_load(self.ctx.f32_type(), p, "").s()?;
                        self.tbaa(x, "elem")?;
                        let x = x.into_float_value();
                        V::F(self.b.build_float_ext(x, self.ctx.f64_type(), "").s()?)
                    }
                    El::I32 | El::Int(_) => {
                        let k = el.int_k().unwrap();
                        let t = self.int_ty(k);
                        let p = unsafe { self.b.build_in_bounds_gep(t, base, &[i], "").s()? };
                        let x = self.b.build_load(t, p, "").s()?;
                        self.tbaa(x, "elem")?;
                        V::I(self.ext_int(x.into_int_value(), k)?)
                    }
                    El::F64 => {
                        let p = unsafe { self.b.build_in_bounds_gep(self.ctx.f64_type(), base, &[i], "").s()? };
                        {
                        let x = self.b.build_load(self.ctx.f64_type(), p, "").s()?;
                        self.tbaa(x, "elem")?;
                        V::F(x.into_float_value())
                    }
                    }
                    El::U8 => {
                        let p = unsafe { self.b.build_in_bounds_gep(self.ctx.i8_type(), base, &[i], "").s()? };
                        let b = self.b.build_load(self.ctx.i8_type(), p, "").s()?;
                        self.tbaa(b, "elem")?;
                        let b = b.into_int_value();
                        V::I(self.b.build_int_z_extend(b, self.ctx.i64_type(), "").s()?)
                    }
                    El::Bool => {
                        let p = unsafe { self.b.build_in_bounds_gep(self.ctx.i8_type(), base, &[i], "").s()? };
                        let b = self.b.build_load(self.ctx.i8_type(), p, "").s()?;
                        self.tbaa(b, "elem")?;
                        let b = b.into_int_value();
                        V::B(self.b.build_int_compare(IntPredicate::NE, b, self.ctx.i8_type().const_zero(), "").s()?)
                    }
                    _ => {
                        let p = unsafe { self.b.build_in_bounds_gep(self.ctx.i64_type(), base, &[i], "").s()? };
                        {
                        let x = self.b.build_load(self.ctx.i64_type(), p, "").s()?;
                        self.tbaa(x, "elem")?;
                        V::I(x.into_int_value())
                    }
                    }
                }
            }
            Node::LeafObj(s) => {
                let p = unsafe { self.b.build_in_bounds_gep(self.ptr, slots[*s].into_pointer_value(), &[i], "").s()? };
                let x = self.b.build_load(self.ptr, p, "elem").s()?;
                self.tbaa(x, "handle")?;
                V::P(x.into_pointer_value(), false)
            }
            Node::LeafRecs(s, _, nf, true) => {
                let i64t = self.ctx.i64_type();
                let at = self.b.build_int_mul(i, i64t.const_int(*nf, false), "").s()?;
                let el = unsafe { self.b.build_in_bounds_gep(i64t, slots[*s].into_pointer_value(), &[at], "").s()? };
                let r = unsafe { self.b.build_gep(self.val_ty(), el, &[i64t.const_all_ones()], "fields_at").s()? };
                V::P(r, false)
            }
            Node::LeafRecs(s, tid, nf, false) => self.recs_lend(slots[*s].into_pointer_value(), i, *tid, *nf)?,
            Node::Scalar(s, t) => self.val_of(slots[*s], *t, false),
            Node::ConstI(v) => V::I(self.ctx.i64_type().const_int(*v as u64, true)),
            Node::ConstF(v) => V::F(self.ctx.f64_type().const_float(*v)),
            Node::Bin(op, a, b) => {
                let x = self.eval_node(a, i, slots)?;
                let y = self.eval_node(b, i, slots)?;
                // (a u64 is read as an i64 of the same bits: marked as
                // one, so meeting a float it is its unsigned value)
                let (x, y) = (unsigned_mark(a, x), unsigned_mark(b, y));
                // (u64's division, order, `⌈ ⌊` and `>>`: unsigned, as the
                // runtime's; a u64 result held as an i64 of its bits)
                if u64_op(*op) && (u64_node(a) || u64_node(b)) && !matches!(x, V::F(_)) && !matches!(y, V::F(_)) {
                    let k = types::Ik::U64;
                    let xn = V::N(self.to_i64(x)?, k);
                    let yn = V::N(self.to_i64(y)?, k);
                    let rt = if matches!(op, BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge) { Ty::Bool } else { Ty::Int(k) };
                    match self.narrow_binary(*op, xn, Ty::Int(k), yn, Ty::Int(k), rt)? {
                        V::N(v, _) => V::I(v),
                        r => r,
                    }
                } else {
                    self.scalar_binary(*op, x, y)?
                }
            }
            Node::Un(op, a) => {
                let x = self.eval_node(a, i, slots)?;
                self.scalar_unary(*op, x)?
            }
            Node::Rev(s, a) => {
                let j = self.b.build_int_sub(slots[*s].into_int_value(), i, "").s()?;
                self.eval_node(a, j, slots)?
            }
            Node::Trans(rs, cs, a) => {
                // (i ≥ 0, R > 0 where there are elements)
                let (r, c) = (slots[*rs].into_int_value(), slots[*cs].into_int_value());
                let q = self.b.build_int_unsigned_div(i, r, "").s()?;
                let m = self.b.build_int_unsigned_rem(i, r, "").s()?;
                let mc = self.b.build_int_nuw_mul(m, c, "").s()?;
                let j = self.b.build_int_nuw_add(mc, q, "tr").s()?;
                self.eval_node(a, j, slots)?
            }
            Node::RowRed(prim, cs, float, a) => {
                // as the runtime's reduction of each row: in order from the
                // first element (⌈ ⌊) or the identity (+ ×)
                let i64t = self.ctx.i64_type();
                let c = slots[*cs].into_int_value();
                let base = self.b.build_int_nuw_mul(i, c, "row").s()?;
                let red = Red::Prim(*prim);
                let init: BasicValueEnum<'ctx> = match prim {
                    Prim::Maximum | Prim::Minimum => {
                        let x = self.eval_node(a, base, slots)?;
                        if *float { self.to_f64(x)?.into() } else { self.to_i64(x)?.into() }
                    }
                    _ => self.identity(Mode::Reduce(red, *float), *float),
                };
                let f = self.b.get_insert_block().and_then(|b| b.get_parent()).ok_or("internal compiler error: a row reduction outside a function")?;
                let pre = self.b.get_insert_block().unwrap();
                let (body, done) = (self.ctx.append_basic_block(f, "row_red"), self.ctx.append_basic_block(f, "row_red_done"));
                let any = self.b.build_int_compare(IntPredicate::SGT, c, i64t.const_zero(), "").s()?;
                self.b.build_conditional_branch(any, body, done).s()?;
                self.b.position_at_end(body);
                let jp = self.b.build_phi(i64t, "j").s()?;
                let ap = self.b.build_phi(init.get_type(), "acc").s()?;
                let j = jp.as_basic_value().into_int_value();
                let k = self.b.build_int_nuw_add(base, j, "").s()?;
                let x = self.eval_node(a, k, slots)?;
                let acc = self.combine(red, *float, ap.as_basic_value(), x)?;
                let j1 = self.b.build_int_nuw_add(j, i64t.const_int(1, false), "").s()?;
                let more = self.b.build_int_compare(IntPredicate::SLT, j1, c, "").s()?;
                let tail = self.b.get_insert_block().unwrap();
                self.b.build_conditional_branch(more, body, done).s()?;
                jp.add_incoming(&[(&i64t.const_zero(), pre), (&j1, tail)]);
                ap.add_incoming(&[(&init, pre), (&acc, tail)]);
                self.b.position_at_end(done);
                let out = self.b.build_phi(init.get_type(), "row_acc").s()?;
                out.add_incoming(&[(&init, pre), (&acc, tail)]);
                let v = out.as_basic_value();
                if *float { V::F(v.into_float_value()) } else { V::I(v.into_int_value()) }
            }
            Node::Narrow(el, a) => {
                let x = self.eval_node(a, i, slots)?;
                match (el, x) {
                    (_, V::B(_)) => x, // a comparison's truth value stays one
                    (El::F32, _) => {
                        let d = self.to_f64(x)?;
                        let f = self.b.build_float_trunc(d, self.ctx.f32_type(), "").s()?;
                        V::F(self.b.build_float_ext(f, self.ctx.f64_type(), "").s()?)
                    }
                    (_, V::F(_)) => x, // (an i32 operand of a float: not narrowed)
                    _ => {
                        // (a whole number wrapped to its type, held as an i64)
                        let k = el.int_k().unwrap_or(types::Ik::I32);
                        let n = self.to_i64(x)?;
                        V::I(self.ext_int(self.trunc_int(n, k)?, k)?)
                    }
                }
            }
            Node::Sel(c, a, b) => {
                let c = self.eval_node(c, i, slots)?;
                let c = self.truth(c)?;
                let (x, y) = (self.eval_node(a, i, slots)?, self.eval_node(b, i, slots)?);
                match (x, y) {
                    (V::I(x), V::I(y)) => V::I(self.b.build_select(c, x, y, "").s()?.into_int_value()),
                    _ => {
                        let (x, y) = (self.to_f64(x)?, self.to_f64(y)?);
                        V::F(self.b.build_select(c, x, y, "").s()?.into_float_value())
                    }
                }
            }
            Node::Shift(s, a) => {
                let j = self.b.build_int_add(i, slots[*s].into_int_value(), "").s()?;
                self.eval_node(a, j, slots)?
            }
            Node::Apply { f, arg, caps, pt, rt, depth, heavy, split, narrow, .. } => {
                let x = self.eval_node(arg, i, slots)?;
                // in a kernel's row loop: the version taking row and column;
                // in one writing bytes: the narrow version (narrow.rs)
                let (f, ij) = match (split, self.split_ij, narrow) {
                    (Some((f2, _)), Some(ij), _) => (f2, Some(ij)),
                    (_, None, Some(g)) if self.narrow_bytes => (g, None),
                    _ => (f, None),
                };
                let x = self.apply_arg(x, *pt)?;
                let mut args = vec![x];
                for c in caps {
                    args.push(slots[*c].into());
                }
                if let Some((ri, cj)) = ij {
                    args.push(ri.into());
                    args.push(cj.into());
                }
                if *depth {
                    args.push(self.ctx.i32_type().const_zero().into()); // a fresh native stack
                }
                let fv = self.module.get_function(f).ok_or("internal compiler error: missing ¨ function")?;
                let call = self.b.build_call(fv, &args, "").s()?;
                // the element's function goes inside the loop (as C's loop
                // body is): its checks that do not depend on the element
                // (divisors, the lists' headers) leave the loop, and the
                // index is known to be ≥ 0. Not for work that may recurse.
                if !*heavy && !*depth {
                    let always = self.ctx.create_enum_attribute(inkwell::attributes::Attribute::get_named_enum_kind_id("alwaysinline"), 0);
                    call.add_attribute(inkwell::attributes::AttributeLoc::Function, always);
                    self.elem_fns.borrow_mut().push(f.clone());
                }
                let r = call.try_as_basic_value().basic().ok_or("internal compiler error: ¨ function returns nothing")?;
                // (a record, a string or a list on the heap made by the
                // function is ours)
                self.val_of(r, *rt, matches!(rt, Ty::Obj(_) | Ty::Tup(_) | Ty::Arr(El::Char | El::I64 | El::F64 | El::U8 | El::Bool, 0)))
            }
        })
    }

    /// The kernel of `xs ¨ f` with a vector version of `f` (simd.rs): W
    /// elements at a time through it, the rest one by one.
    fn emit_simd_kernel(&mut self, root: &Node, plan: &Plan<'ctx>, el: El) -> R<Option<FunctionValue<'ctx>>> {
        let Node::Apply { arg, caps, pt, rt, simd: Some((vname, guards)), depth: false, .. } = root else { return Ok(None) };
        let guards = guards.clone();
        let Some(vf) = self.module.get_function(vname) else { return Ok(None) };
        let (arg, caps, pt, rt) = (arg.as_ref().clone(), caps.clone(), *pt, *rt);
        let w = super::simd::lanes() as u64;
        self.lambdas += 1;
        let i64t = self.ctx.i64_type();
        let ft = self.ctx.void_type().fn_type(&[self.ptr.into(), i64t.into(), i64t.into()], false);
        let f = self.module.add_function(&self.kernel_name(), ft, Some(Linkage::Internal));
        let kinds: Vec<BasicTypeEnum<'ctx>> = plan.slots.iter().map(|v| v.get_type()).collect();
        let nslots = kinds.len();
        let root = root.clone();
        let live = plan.live.clone();
        self.in_new_fn(f, |cg| {
            let ctxp = f.get_nth_param(0).unwrap().into_pointer_value();
            let lo = f.get_nth_param(1).unwrap().into_int_value();
            let hi = f.get_nth_param(2).unwrap().into_int_value();
            let arr = i64t.array_type((nslots + 3) as u32);
            let load = |cg: &Self, k: usize, t: BasicTypeEnum<'ctx>| -> R<BasicValueEnum<'ctx>> {
                let p = unsafe { cg.b.build_in_bounds_gep(arr, ctxp, &[i64t.const_zero(), i64t.const_int(k as u64, false)], "").s()? };
                if t.is_int_type() && t.into_int_type().get_bit_width() == 1 {
                    let w = cg.b.build_load(i64t, p, "").s()?.into_int_value();
                    return Ok(cg.b.build_int_truncate(w, cg.ctx.bool_type(), "").s()?.into());
                }
                // a list or record kept in registers: the slot holds a
                // pointer to it (pack_ctx)
                if t.is_struct_type() || t.is_array_type() {
                    let at = cg.b.build_load(cg.ptr, p, "").s()?.into_pointer_value();
                    return cg.b.build_load(t, at, "").s();
                }
                cg.b.build_load(t, p, "").s()
            };
            let mut slots = Vec::new();
            for (k, t) in kinds.iter().enumerate() {
                let v = load(cg, k, *t)?;
                if let Some((_, lt)) = live.iter().find(|(s, _)| *s == k)
                    && v.is_pointer_value()
                {
                    cg.assume_live(v, *lt)?;
                }
                slots.push(v);
            }
            let out: BasicValueEnum = load(cg, nslots, cg.ptr.into())?;
            let mask = {
                let b1 = cg.ctx.bool_type().const_int(1, false);
                inkwell::types::VectorType::const_vector(&vec![b1; w as usize])
            };
            // W at a time
            let entry = cg.b.get_insert_block().unwrap();
            let vhead = cg.ctx.append_basic_block(f, "vhead");
            let vbody = cg.ctx.append_basic_block(f, "vbody");
            let shead = cg.ctx.append_basic_block(f, "shead");
            let sbody = cg.ctx.append_basic_block(f, "sbody");
            let done = cg.ctx.append_basic_block(f, "done");
            // a divisor the scalar code would check (0) or overflow on (-1):
            // everything one by one
            let mut ok = cg.ctx.bool_type().const_int(1, false);
            for g in &guards {
                let v = slots[*g].into_int_value();
                let v = if v.get_type().get_bit_width() < 64 { cg.b.build_int_s_extend(v, i64t, "").s()? } else { v };
                let nz = cg.b.build_int_compare(IntPredicate::NE, v, i64t.const_zero(), "").s()?;
                let nm = cg.b.build_int_compare(IntPredicate::NE, v, i64t.const_all_ones(), "").s()?;
                ok = cg.b.build_and(ok, nz, "").s()?;
                ok = cg.b.build_and(ok, nm, "").s()?;
            }
            let pre = cg.ctx.append_basic_block(f, "vpre");
            cg.b.build_conditional_branch(ok, pre, shead).s()?;
            cg.b.position_at_end(pre);
            cg.b.build_unconditional_branch(vhead).s()?;
            cg.b.position_at_end(vhead);
            let iv = cg.b.build_phi(i64t, "i").s()?;
            iv.add_incoming(&[(&lo, pre)]);
            let i = iv.as_basic_value().into_int_value();
            let end = cg.b.build_int_add(i, i64t.const_int(w, false), "").s()?;
            let fits = cg.b.build_int_compare(IntPredicate::SLE, end, hi, "").s()?;
            cg.b.build_conditional_branch(fits, vbody, shead).s()?;
            cg.b.position_at_end(vbody);
            let vt = cg.vty_of(pt).ok_or("internal compiler error: simd parameter")?;
            let mut xv = vt.get_undef();
            for j in 0..w {
                let ij = cg.b.build_int_add(i, i64t.const_int(j, false), "").s()?;
                let x = cg.eval_node(&arg, ij, &slots)?;
                let x = cg.lane_value(x, pt)?;
                xv = cg.b.build_insert_element(xv, x, cg.ctx.i32_type().const_int(j, false), "").s()?;
            }
            let mut args: Vec<BasicMetadataValueEnum> = vec![xv.into()];
            for c in &caps {
                args.push(slots[*c].into());
            }
            args.push(mask.into());
            let r = cg.b.build_call(vf, &args, "").s()?.try_as_basic_value().basic().ok_or("internal compiler error: simd result")?.into_vector_value();
            // bytes: every lane 0 … 255, then stored as W bytes at once (the
            // lanes one by one only to stop at the first that is not)
            let rti = r.get_type().get_element_type();
            let vnext = if el == El::U8 && rti.is_int_type() && rti.into_int_type().get_bit_width() == 64 {
                let lim = inkwell::types::VectorType::const_vector(&vec![i64t.const_int(255, false); w as usize]);
                let big = cg.b.build_int_compare(IntPredicate::UGT, r, lim, "").s()?;
                let bad = cg.any(big)?;
                let vstore = cg.ctx.append_basic_block(f, "vbytes");
                let vlanes = cg.ctx.append_basic_block(f, "vbytes_bad");
                let vnext = cg.ctx.append_basic_block(f, "vbytes_done");
                cg.b.build_conditional_branch(bad, vlanes, vstore).s()?;
                cg.b.position_at_end(vstore);
                let bytes = cg.b.build_int_truncate(r, cg.ctx.i8_type().vec_type(w as u32), "").s()?;
                let p = unsafe { cg.b.build_in_bounds_gep(cg.ctx.i8_type(), out.into_pointer_value(), &[i], "").s()? };
                let st = cg.b.build_store(p, bytes).s()?;
                st.set_alignment(1).map_err(|e| e.to_string())?;
                cg.tbaa(st, "elem")?;
                cg.b.build_unconditional_branch(vnext).s()?;
                cg.b.position_at_end(vlanes);
                Some(vnext)
            } else {
                None
            };
            for j in 0..w {
                let ij = cg.b.build_int_add(i, i64t.const_int(j, false), "").s()?;
                let x = cg.b.build_extract_element(r, cg.ctx.i32_type().const_int(j, false), "").s()?;
                let v = cg.val_of(x, rt, false);
                cg.store_elem(out, el, ij, v)?;
            }
            if let Some(vnext) = vnext {
                cg.b.build_unconditional_branch(vnext).s()?;
                cg.b.position_at_end(vnext);
            }
            let vlatch = cg.b.get_insert_block().unwrap();
            cg.b.build_unconditional_branch(vhead).s()?;
            iv.add_incoming(&[(&end, vlatch)]);
            // the rest, one by one
            cg.b.position_at_end(shead);
            let jv = cg.b.build_phi(i64t, "j").s()?;
            jv.add_incoming(&[(&i, vhead), (&lo, entry)]);
            let j = jv.as_basic_value().into_int_value();
            let more = cg.b.build_int_compare(IntPredicate::SLT, j, hi, "").s()?;
            cg.b.build_conditional_branch(more, sbody, done).s()?;
            cg.b.position_at_end(sbody);
            let v = cg.eval_node(&root, j, &slots)?;
            cg.store_elem(out, el, j, v)?;
            let j1 = cg.b.build_int_add(j, i64t.const_int(1, false), "").s()?;
            let slatch = cg.b.get_insert_block().unwrap();
            cg.b.build_unconditional_branch(shead).s()?;
            jv.add_incoming(&[(&j1, slatch)]);
            cg.b.position_at_end(done);
            cg.b.build_return(None).s()?;
            Ok(())
        })?;
        Ok(Some(f))
    }

    /// An element as a lane of a vector of type `t` (as Apply converts it).
    fn lane_value(&self, x: V<'ctx>, t: Ty) -> R<BasicValueEnum<'ctx>> {
        Ok(match t {
            Ty::F64 => self.to_f64(x)?.into(),
            Ty::Bool => self.truth(x)?.into(),
            Ty::F32 | Ty::I32 | Ty::Int(_) => {
                let n = self.narrow_to(x, t, "argument")?;
                self.basic(n)
            }
            _ => self.to_i64(x)?.into(),
        })
    }

    fn vty_of(&self, t: Ty) -> Option<inkwell::types::VectorType<'ctx>> {
        let w = super::simd::lanes();
        Some(match t {
            Ty::F64 => self.ctx.f64_type().vec_type(w),
            Ty::F32 => self.ctx.f32_type().vec_type(w),
            Ty::I64 => self.ctx.i64_type().vec_type(w),
            Ty::I32 => self.ctx.i32_type().vec_type(w),
            Ty::Int(k) => self.int_ty(k).vec_type(w),
            Ty::Bool => self.ctx.bool_type().vec_type(w),
            _ => return None,
        })
    }

    /// Generate `void kernel(ptr ctx, i64 lo, i64 hi)`.
    fn emit_kernel(&mut self, root: &Node, plan: &Plan<'ctx>, mode: Mode) -> R<FunctionValue<'ctx>> {
        // a kernel writing bytes: a map's function as its narrow version,
        // which LLVM runs in vectors of 16- or 32-bit lanes (narrow.rs)
        let saved = std::mem::replace(&mut self.narrow_bytes, matches!(mode, Mode::Map(El::U8)));
        // (and one whose function's result is proven a byte: stored as it is)
        let known = std::mem::replace(&mut self.bytes_known, bytes_proven(root, mode));
        let k = self.emit_kernel_(root, plan, mode);
        // its index in 32 bits where its end allows (a second copy, chosen
        // when the kernel starts)
        let k = match k {
            Ok(k64) if self.index32_pays(root, plan, mode) => {
                self.iv32 = true;
                let k32 = self.emit_kernel_(root, plan, mode);
                self.iv32 = false;
                k32.and_then(|k32| self.kernel_pick(k32, k64))
            }
            k => k,
        };
        self.narrow_bytes = saved;
        self.bytes_known = known;
        k
    }

    /// Whether a kernel whose length is not known when compiling gains a
    /// copy counting in 32 bits: its function divides by a constant (`i %
    /// 251`, `i div w()`), which vector units do on 32-bit lanes (a high
    /// multiply), and on 64-bit ones not at all. A known length already counts so (below);
    /// a map with a vector version has its own loop.
    fn index32_pays(&self, root: &Node, plan: &Plan<'ctx>, mode: Mode) -> bool {
        if self.opt_level < 2 || self.iv32 || plan.lens.iter().any(|l| l.get_zero_extended_constant().is_some()) || split_of(root).is_some() {
            return false;
        }
        let Node::Apply { f, simd, heavy, .. } = root else { return false };
        if *heavy || matches!(mode, Mode::Scan(..)) || (matches!(mode, Mode::Map(_)) && simd.is_some()) {
            return false;
        }
        let Some(fv) = self.module.get_function(f) else { return false };
        // (a function calling others, which loop or may: no vector loop
        // either way, and the copy only grew `hashmap`'s probes, +23%)
        let calls = fv.get_basic_blocks().iter().any(|b| {
            let mut i = b.get_first_instruction();
            while let Some(x) = i {
                // (intrinsics, and the failures that end the program, aside)
                let callee = x.get_num_operands().checked_sub(1).and_then(|k| x.get_operand(k)).and_then(|o| o.value()).filter(|v| v.is_pointer_value()).map(|v| v.into_pointer_value().get_name().to_bytes().to_vec());
                let quiet = callee.as_deref().is_some_and(|n| n.starts_with(b"llvm.") || n.ends_with(b"_fail") || n == b"mim_panic" || n == b"mim_panic_at");
                if x.get_opcode() == inkwell::values::InstructionOpcode::Call && !quiet {
                    return true;
                }
                i = x.get_next_instruction();
            }
            false
        });
        !calls && fv.get_basic_blocks().iter().any(|b| {
            let mut i = b.get_first_instruction();
            while let Some(x) = i {
                // (by a number written in the program, not a power of two:
                // a multiply by its inverse; a runtime divisor stays a
                // division in either width, and a power of two a shift)
                let divides = { use inkwell::values::InstructionOpcode as O; matches!(x.get_opcode(), O::SRem | O::URem | O::SDiv | O::UDiv) };
                let k = x.get_operand(1).and_then(|o| o.value()).filter(|v| v.is_int_value()).and_then(|v| v.into_int_value().get_sign_extended_constant());
                if divides && k.is_some_and(|k| k.unsigned_abs() > 1 && !k.unsigned_abs().is_power_of_two()) {
                    return true;
                }
                i = x.get_next_instruction();
            }
            false
        })
    }

    /// A kernel running `k32` (its index counted in 32 bits) when its chunk
    /// ends at or below 2^32 - 1, else `k64`: both put in it.
    fn kernel_pick(&mut self, k32: FunctionValue<'ctx>, k64: FunctionValue<'ctx>) -> R<FunctionValue<'ctx>> {
        self.lambdas += 1;
        let f = self.module.add_function(&self.kernel_name(), k64.get_type(), Some(Linkage::Internal));
        self.kernels.push(f.get_name().to_string_lossy().into_owned());
        let inline = self.ctx.create_enum_attribute(inkwell::attributes::Attribute::get_named_enum_kind_id("alwaysinline"), 0);
        for k in [k32, k64] {
            k.add_attribute(inkwell::attributes::AttributeLoc::Function, inline);
        }
        self.in_new_fn(f, |cg| {
            let args: Vec<BasicMetadataValueEnum<'ctx>> = f.get_param_iter().map(|p| p.into()).collect();
            let hi = f.get_nth_param(2).unwrap().into_int_value();
            let small = cg.b.build_int_compare(IntPredicate::ULE, hi, cg.ctx.i64_type().const_int(u32::MAX as u64, false), "").s()?;
            let (a, b) = (cg.ctx.append_basic_block(f, "i32"), cg.ctx.append_basic_block(f, "i64"));
            cg.b.build_conditional_branch(small, a, b).s()?;
            for (bb, k) in [(a, k32), (b, k64)] {
                cg.b.position_at_end(bb);
                cg.b.build_call(k, &args, "").s()?;
                cg.b.build_return(None).s()?;
            }
            Ok(())
        })?;
        Ok(f)
    }

    /// For a sum, largest or least of numbers whose range fits in 32 bits:
    /// the most elements a block of its 32-bit accumulator takes
    /// (`narrow_reduce`).
    fn narrow_acc(&self, root: &Node, mode: Mode) -> Option<u64> {
        match mode {
            Mode::Reduce(Red::Prim(p @ (Prim::Sum | Prim::Maximum | Prim::Minimum)), false) if self.opt_level >= 2 => node_range(root).and_then(|(l, h)| {
                let m = l.unsigned_abs().max(h.unsigned_abs());
                let kb = if p == Prim::Sum { i32::MAX as u64 / m.max(1) } else { 1 << 62 };
                (m <= i32::MAX as u64 && kb >= MIN_BLOCK).then_some(kb)
            }),
            _ => None,
        }
    }

    fn emit_kernel_(&mut self, root: &Node, plan: &Plan<'ctx>, mode: Mode) -> R<FunctionValue<'ctx>> {
        // (writing bytes with a narrow version: that, rather than vectors
        // of 64-bit lanes)
        let narrow = self.narrow_bytes && matches!(root, Node::Apply { narrow: Some(_), .. });
        if let Mode::Map(el) = mode
            && !narrow
            && let Some(k) = self.emit_simd_kernel(root, plan, el)?
        {
            return Ok(k);
        }
        // a map over `⍳ m` whose function takes row and column: the slot
        // holding the row's width
        let split_w = match mode {
            Mode::Map(_) => split_of(root),
            _ => None,
        };
        self.lambdas += 1;
        let i64t = self.ctx.i64_type();
        let ft = self.ctx.void_type().fn_type(&[self.ptr.into(), i64t.into(), i64t.into()], false);
        let f = self.module.add_function(&self.kernel_name(), ft, Some(Linkage::Internal));
        self.kernels.push(f.get_name().to_string_lossy().into_owned());
        // slot types in the kernel mirror the caller's values
        let kinds: Vec<BasicTypeEnum<'ctx>> = plan.slots.iter().map(|v| v.get_type()).collect();
        let nslots = kinds.len();
        let root = root.clone();
        let live = plan.live.clone();
        // the length, when the program says it (⍳ 100000000): a known bound
        // (or, in the copy `index32_pays` asks for, one that fits in 32 bits)
        let known_len = if self.iv32 { Some(u32::MAX as u64) } else { plan.lens.iter().find_map(|l| l.get_zero_extended_constant()) };
        // a sum, largest or least of numbers whose range fits in 32 bits:
        // in a 32-bit accumulator, so a vector holds twice the lanes (and
        // a product of two narrow numbers is a 32-bit multiply, which
        // vector units have and 64-bit ones mostly do not); a sum in blocks
        // of as many elements as cannot pass 2³¹ - 1, each block's sum
        // added into the 64-bit total. Blocks of at least 1024: numbers
        // larger than 2³¹ / 1024 summed in 64 bits as before (blocks of a few
        // made `catalan`'s and `bigmul`'s sums of products twice as slow)
        let narrow_acc = self.narrow_acc(&root, mode);
        self.in_new_fn(f, |cg| {
            let ctxp = f.get_nth_param(0).unwrap().into_pointer_value();
            let lo = f.get_nth_param(1).unwrap().into_int_value();
            let hi = f.get_nth_param(2).unwrap().into_int_value();
            let arr = i64t.array_type((nslots + 3) as u32);
            let load = |cg: &Self, k: usize, t: BasicTypeEnum<'ctx>| -> R<BasicValueEnum<'ctx>> {
                let p = unsafe { cg.b.build_in_bounds_gep(arr, ctxp, &[i64t.const_zero(), i64t.const_int(k as u64, false)], "").s()? };
                if t.is_int_type() && t.into_int_type().get_bit_width() == 1 {
                    let w = cg.b.build_load(i64t, p, "").s()?.into_int_value();
                    return Ok(cg.b.build_int_truncate(w, cg.ctx.bool_type(), "").s()?.into());
                }
                // a list or record kept in registers: the slot holds a
                // pointer to it (pack_ctx)
                if t.is_struct_type() || t.is_array_type() {
                    let at = cg.b.build_load(cg.ptr, p, "").s()?.into_pointer_value();
                    return cg.b.build_load(t, at, "").s();
                }
                cg.b.build_load(t, p, "").s()
            };
            let mut slots = Vec::new();
            for (k, t) in kinds.iter().enumerate() {
                let v = load(cg, k, *t)?;
                if let Some((_, lt)) = live.iter().find(|(s, _)| *s == k)
                    && v.is_pointer_value()
                {
                    cg.assume_live(v, *lt)?;
                }
                slots.push(v);
            }
            let out = load(cg, nslots, cg.ptr.into())?.into_pointer_value();
            // chunks start at 0 or later: indices are never negative, which
            // lets LLVM drop the sign fix-ups of floored `%` and `div`
            let nonneg = cg.b.build_int_compare(IntPredicate::SGE, lo, i64t.const_zero(), "").s()?;
            let assume = Intrinsic::find("llvm.assume")
                .and_then(|i| i.get_declaration(&cg.module, &[]))
                .ok_or("internal compiler error: llvm.assume")?;
            cg.b.build_call(assume, &[nonneg.into()], "").s()?;
            // (and end there or later: what lets LLVM split off a loop's
            // middle, where it reads nothing past an edge)
            let hi_ok = cg.b.build_int_compare(IntPredicate::SGE, hi, i64t.const_zero(), "").s()?;
            cg.b.build_call(assume, &[hi_ok.into()], "").s()?;
            // a scan's chunk starts from what the chunks before it combine to
            let scan_start: Option<BasicValueEnum<'ctx>> = match mode {
                Mode::Scan(_, el) => {
                    let grain = load(cg, nslots + 1, i64t.into())?.into_int_value();
                    let offs = load(cg, nslots + 2, cg.ptr.into())?.into_pointer_value();
                    let k = cg.b.build_int_signed_div(lo, grain, "").s()?;
                    let t: BasicTypeEnum = if el == El::F64 { cg.ctx.f64_type().into() } else { i64t.into() };
                    let p = unsafe { cg.b.build_in_bounds_gep(t, offs, &[k], "").s()? };
                    Some(cg.b.build_load(t, p, "").s()?)
                }
                _ => None,
            };
            if let (Some(kb), Mode::Reduce(Red::Prim(prim), _)) = (narrow_acc, mode) {
                let accd = cg.narrow_reduce(&root, &slots, prim, (lo, hi), kb, known_len)?;
                let grain = load(cg, nslots + 1, i64t.into())?.into_int_value();
                let k = cg.b.build_int_signed_div(lo, grain, "").s()?;
                let p = unsafe { cg.b.build_in_bounds_gep(i64t, out, &[k], "").s()? };
                cg.b.build_store(p, accd).s()?;
                cg.b.build_return(None).s()?;
                return Ok(());
            }
            // a width above 0: rows and columns as two loops (below); else
            // the one loop, the function computing them
            let nest = match split_w {
                Some(w) => {
                    let wv = slots[w].into_int_value();
                    let pos = cg.b.build_int_compare(IntPredicate::SGT, wv, i64t.const_zero(), "").s()?;
                    let (nest, flat) = (cg.ctx.append_basic_block(f, "rows"), cg.ctx.append_basic_block(f, "flat"));
                    cg.b.build_conditional_branch(pos, nest, flat).s()?;
                    cg.b.position_at_end(flat);
                    Some((nest, wv))
                }
                None => None,
            };
            let entry = cg.b.get_insert_block().unwrap();
            let body = cg.ctx.append_basic_block(f, "body");
            let done = cg.ctx.append_basic_block(f, "done");
            let empty = cg.b.build_int_compare(IntPredicate::SGE, lo, hi, "").s()?;
            cg.b.build_conditional_branch(empty, done, body).s()?;
            cg.b.position_at_end(body);
            let iphi = cg.b.build_phi(i64t, "i").s()?;
            let (acc_ty, float) = match mode {
                Mode::Reduce(_, fl) => (if fl { cg.ctx.f64_type().as_basic_type_enum() } else { i64t.as_basic_type_enum() }, fl),
                Mode::Scan(_, el) => (if el == El::F64 { cg.ctx.f64_type().as_basic_type_enum() } else { i64t.as_basic_type_enum() }, el == El::F64),
                Mode::Map(_) => (i64t.as_basic_type_enum(), false),
            };
            let accphi = cg.b.build_phi(acc_ty, "acc").s()?;
            let i = iphi.as_basic_value().into_int_value();
            // a length the program states that fits in 32 bits: the index is
            // computed with as a visibly small number, so LLVM can work in
            // 32-bit lanes (twice as many per SIMD register), as C does
            let iv = match known_len {
                Some(n) if n <= u32::MAX as u64 => {
                    let t = cg.b.build_int_truncate(i, cg.ctx.i32_type(), "").s()?;
                    cg.b.build_int_z_extend(t, i64t, "i32").s()?
                }
                _ => i,
            };
            // (records stored flat, each written into its place by the
            // function's version: nothing made to be stored)
            let into = match (&cg.recs_into, &root, mode) {
                (Some((g, nf)), Node::Apply { arg, caps, pt, .. }, Mode::Map(_)) => Some((g.clone(), *nf, arg.clone(), caps.clone(), *pt)),
                _ => None,
            };
            let v = match &into {
                Some((g, nf, arg, caps, pt)) => {
                    let at = cg.b.build_int_mul(i, i64t.const_int(*nf, false), "").s()?;
                    let el = unsafe { cg.b.build_in_bounds_gep(i64t, out, &[at], "").s()? };
                    let place = unsafe { cg.b.build_gep(cg.val_ty(), el, &[i64t.const_all_ones()], "fields_at").s()? };
                    let x = cg.eval_node(arg, iv, &slots)?;
                    let mut args = vec![cg.apply_arg(x, *pt)?];
                    for c in caps {
                        args.push(slots[*c].into());
                    }
                    args.push(place.into());
                    let fv = cg.module.get_function(g).ok_or("internal compiler error: missing ¨ function")?;
                    let call = cg.b.build_call(fv, &args, "").s()?;
                    let always = cg.ctx.create_enum_attribute(inkwell::attributes::Attribute::get_named_enum_kind_id("alwaysinline"), 0);
                    call.add_attribute(inkwell::attributes::AttributeLoc::Function, always);
                    V::I(i64t.const_zero())
                }
                None => cg.eval_node(&root, iv, &slots)?,
            };
            let acc = accphi.as_basic_value();
            let next_acc: BasicValueEnum = match mode {
                Mode::Map(_) if into.is_some() => acc,
                Mode::Map(el) => {
                    cg.store_elem(out.into(), el, i, v)?;
                    acc
                }
                Mode::Reduce(red, _) => cg.combine(red, float, acc, v)?,
                Mode::Scan(prim, el) => {
                    let next = cg.combine(Red::Prim(prim), float, acc, v)?;
                    let (t, p): (BasicTypeEnum, _) = if el == El::F64 {
                        (cg.ctx.f64_type().into(), unsafe { cg.b.build_in_bounds_gep(cg.ctx.f64_type(), out, &[i], "").s()? })
                    } else {
                        (i64t.into(), unsafe { cg.b.build_in_bounds_gep(i64t, out, &[i], "").s()? })
                    };
                    let _ = t;
                    let st = cg.b.build_store(p, next).s()?;
                    cg.tbaa(st, "elem")?;
                    next
                }
            };
            // (no overflow, either way: i < hi; which keeps i known not
            // negative when LLVM folds the loop's end into an index check)
            // (but a scan's left for LLVM to find so: told, it keeps the
            // loop's end a `<`, and the running total then waits on a
            // multiply its `%` folds in)
            let i1 = if matches!(mode, Mode::Scan(..)) {
                cg.b.build_int_add(i, i64t.const_int(1, false), "").s()?
            } else {
                let i1 = cg.b.build_int_nsw_add(i, i64t.const_int(1, false), "").s()?;
                if let Some(a) = i1.as_instruction() {
                    a.set_no_unsigned_wrap_flag(true).s()?;
                }
                i1
            };
            let more = cg.b.build_int_compare(IntPredicate::SLT, i1, hi, "").s()?;
            let latch = cg.b.get_insert_block().unwrap();
            cg.b.build_conditional_branch(more, body, done).s()?;
            iphi.add_incoming(&[(&lo, entry), (&i1, latch)]);
            let ident = scan_start.unwrap_or_else(|| cg.identity(mode, float));
            accphi.add_incoming(&[(&ident, entry), (&next_acc, latch)]);
            cg.b.position_at_end(done);
            if let Mode::Reduce(..) = mode {
                // partials[lo / grain] = acc   (an empty chunk keeps the identity)
                let accd = cg.b.build_phi(acc_ty, "accd").s()?;
                accd.add_incoming(&[(&ident, entry), (&next_acc, latch)]);
                let grain = load(cg, nslots + 1, i64t.into())?.into_int_value();
                let k = cg.b.build_int_signed_div(lo, grain, "").s()?;
                let p = unsafe { cg.b.build_in_bounds_gep(acc_ty, out, &[k], "").s()? };
                cg.b.build_store(p, accd.as_basic_value()).s()?;
            }
            cg.b.build_return(None).s()?;
            if let (Some((nest, w)), Mode::Map(el)) = (nest, mode) {
                cg.b.position_at_end(nest);
                cg.row_loops(f, &root, &slots, out, el, lo, hi, w, known_len, done)?;
            }
            Ok(())
        })?;
        Ok(f)
    }

    /// The map's elements lo … hi - 1 as rows of `w` (> 0): a loop over the
    /// rows, each a loop over its columns, the function given the row and
    /// the column (one division per chunk, none per element; the inner loop
    /// a plain count, which LLVM can vectorise).
    #[allow(clippy::too_many_arguments)]
    fn row_loops(&mut self, f: FunctionValue<'ctx>, root: &Node, slots: &[BasicValueEnum<'ctx>], out: PointerValue<'ctx>, el: El, lo: IntValue<'ctx>, hi: IntValue<'ctx>, w: IntValue<'ctx>, known_len: Option<u64>, done: inkwell::basic_block::BasicBlock<'ctx>) -> R<()> {
        let i64t = self.ctx.i64_type();
        let start = self.b.get_insert_block().unwrap();
        let (outer, inner, latch) = (self.ctx.append_basic_block(f, "row"), self.ctx.append_basic_block(f, "col"), self.ctx.append_basic_block(f, "row_next"));
        // (lo ≥ 0, w > 0)
        let i0 = self.b.build_int_unsigned_div(lo, w, "").s()?;
        let j0 = self.b.build_int_unsigned_rem(lo, w, "").s()?;
        let empty = self.b.build_int_compare(IntPredicate::SGE, lo, hi, "").s()?;
        self.b.build_conditional_branch(empty, done, outer).s()?;
        self.b.position_at_end(outer);
        let p0 = self.b.build_phi(i64t, "p0").s()?;
        let ri = self.b.build_phi(i64t, "r").s()?;
        let js = self.b.build_phi(i64t, "c0").s()?;
        let (p0v, riv, jsv) = (p0.as_basic_value().into_int_value(), ri.as_basic_value().into_int_value(), js.as_basic_value().into_int_value());
        // the row ends at its width or at hi (no overflow: both > p0)
        let left = self.b.build_int_sub(hi, p0v, "").s()?;
        let room = self.b.build_int_sub(w, jsv, "").s()?;
        let less = self.b.build_int_compare(IntPredicate::SLT, left, room, "").s()?;
        let take = self.b.build_select(less, left, room, "").s()?.into_int_value();
        let end = self.b.build_int_add(p0v, take, "row_end").s()?;
        self.b.build_unconditional_branch(inner).s()?;
        self.b.position_at_end(inner);
        let pp = self.b.build_phi(i64t, "p").s()?;
        let cj = self.b.build_phi(i64t, "c").s()?;
        let (p, c) = (pp.as_basic_value().into_int_value(), cj.as_basic_value().into_int_value());
        let iv = match known_len {
            Some(n) if n <= u32::MAX as u64 => {
                let t = self.b.build_int_truncate(p, self.ctx.i32_type(), "").s()?;
                self.b.build_int_z_extend(t, i64t, "i32").s()?
            }
            _ => p,
        };
        self.split_ij = Some((riv, c));
        let v = self.eval_node(root, iv, slots);
        self.split_ij = None;
        self.store_elem(out.into(), el, p, v?)?;
        let one = i64t.const_int(1, false);
        // (no overflow: p < hi, c < w)
        let (p1, c1) = (self.b.build_int_nsw_add(p, one, "").s()?, self.b.build_int_nsw_add(c, one, "").s()?);
        for a in [p1, c1].iter().filter_map(|v| v.as_instruction()) {
            a.set_no_unsigned_wrap_flag(true).s()?;
        }
        let more = self.b.build_int_compare(IntPredicate::SLT, p1, end, "").s()?;
        let tail = self.b.get_insert_block().unwrap();
        self.b.build_conditional_branch(more, inner, latch).s()?;
        pp.add_incoming(&[(&p0v, outer), (&p1, tail)]);
        cj.add_incoming(&[(&jsv, outer), (&c1, tail)]);
        self.b.position_at_end(latch);
        let r1 = self.b.build_int_add(riv, one, "").s()?;
        let rest = self.b.build_int_compare(IntPredicate::SLT, end, hi, "").s()?;
        self.b.build_conditional_branch(rest, outer, done).s()?;
        p0.add_incoming(&[(&lo, start), (&end, latch)]);
        ri.add_incoming(&[(&i0, start), (&r1, latch)]);
        js.add_incoming(&[(&j0, start), (&i64t.const_zero(), latch)]);
        Ok(())
    }

    /// A reduction kernel's loop over `lo … hi - 1` with a 32-bit
    /// accumulator (`narrow_acc`): blocks of at most `kb` elements, each
    /// summed (or its largest or least found) in 32 bits, then combined into
    /// the 64-bit result (the identity for an empty chunk).
    fn narrow_reduce(&mut self, root: &Node, slots: &[BasicValueEnum<'ctx>], prim: Prim, (lo, hi): (IntValue<'ctx>, IntValue<'ctx>), kb: u64, known_len: Option<u64>) -> R<IntValue<'ctx>> {
        let (i64t, i32t) = (self.ctx.i64_type(), self.ctx.i32_type());
        let f = self.cur_fn.unwrap();
        let entry = self.b.get_insert_block().unwrap();
        let (outer, body, bdone, done) = (self.ctx.append_basic_block(f, "nb_outer"), self.ctx.append_basic_block(f, "nb_body"), self.ctx.append_basic_block(f, "nb_block_done"), self.ctx.append_basic_block(f, "nb_done"));
        let ident = self.identity(Mode::Reduce(Red::Prim(prim), false), false);
        let ident32 = match prim {
            Prim::Maximum => i32t.const_int(i32::MIN as u64, true),
            Prim::Minimum => i32t.const_int(i32::MAX as u64, true),
            _ => i32t.const_zero(),
        };
        let empty = self.b.build_int_compare(IntPredicate::SGE, lo, hi, "").s()?;
        self.b.build_conditional_branch(empty, done, outer).s()?;
        // a block: b … min(b + kb, hi) - 1
        self.b.position_at_end(outer);
        let bphi = self.b.build_phi(i64t, "nb_b").s()?;
        let tphi = self.b.build_phi(i64t, "nb_total").s()?;
        let b0 = bphi.as_basic_value().into_int_value();
        // (a block starts at 0 or later, as the chunk does: LLVM then drops
        // the sign fix-ups of floored `%` and `div` of the index)
        let nonneg = self.b.build_int_compare(IntPredicate::SGE, b0, i64t.const_zero(), "").s()?;
        let assume = Intrinsic::find("llvm.assume").and_then(|i| i.get_declaration(&self.module, &[])).ok_or("internal compiler error: llvm.assume")?;
        self.b.build_call(assume, &[nonneg.into()], "").s()?;
        let room = self.b.build_int_sub(hi, b0, "").s()?;
        let short = self.b.build_int_compare(IntPredicate::ULE, room, i64t.const_int(kb, false), "").s()?;
        let kbv = self.b.build_int_nsw_add(b0, i64t.const_int(kb, false), "").s()?;
        let bend = self.b.build_select(short, hi, kbv, "nb_end").s()?.into_int_value();
        self.b.build_unconditional_branch(body).s()?;
        self.b.position_at_end(body);
        let iphi = self.b.build_phi(i64t, "i").s()?;
        let aphi = self.b.build_phi(i32t, "acc32").s()?;
        let i = iphi.as_basic_value().into_int_value();
        let iv = match known_len {
            Some(n) if n <= u32::MAX as u64 => {
                let t = self.b.build_int_truncate(i, i32t, "").s()?;
                self.b.build_int_z_extend(t, i64t, "i32").s()?
            }
            _ => i,
        };
        let v = self.eval_node(root, iv, slots)?;
        let x = self.to_i64(v)?;
        let x = self.b.build_int_truncate(x, i32t, "").s()?;
        let a = aphi.as_basic_value().into_int_value();
        let next = match prim {
            // (no block's sum passes 2³¹ - 1: kb was chosen so)
            Prim::Sum => self.b.build_int_nsw_add(a, x, "").s()?,
            Prim::Maximum => {
                let c = self.b.build_int_compare(IntPredicate::SGT, x, a, "").s()?;
                self.b.build_select(c, x, a, "").s()?.into_int_value()
            }
            _ => {
                let c = self.b.build_int_compare(IntPredicate::SLT, x, a, "").s()?;
                self.b.build_select(c, x, a, "").s()?.into_int_value()
            }
        };
        let i1 = self.b.build_int_nsw_add(i, i64t.const_int(1, false), "").s()?;
        if let Some(a) = i1.as_instruction() {
            a.set_no_unsigned_wrap_flag(true).s()?;
        }
        let more = self.b.build_int_compare(IntPredicate::SLT, i1, bend, "").s()?;
        let latch = self.b.get_insert_block().unwrap();
        self.b.build_conditional_branch(more, body, bdone).s()?;
        iphi.add_incoming(&[(&b0, outer), (&i1, latch)]);
        aphi.add_incoming(&[(&ident32, outer), (&next, latch)]);
        self.b.position_at_end(bdone);
        let wide = self.b.build_int_s_extend(next, i64t, "").s()?;
        let t1 = self.combine(Red::Prim(prim), false, tphi.as_basic_value(), V::I(wide))?;
        let more_b = self.b.build_int_compare(IntPredicate::SLT, bend, hi, "").s()?;
        self.b.build_conditional_branch(more_b, outer, done).s()?;
        bphi.add_incoming(&[(&lo, entry), (&bend, bdone)]);
        tphi.add_incoming(&[(&ident, entry), (&t1, bdone)]);
        self.b.position_at_end(done);
        let res = self.b.build_phi(i64t, "nb_red").s()?;
        res.add_incoming(&[(&ident, entry), (&t1, bdone)]);
        Ok(res.as_basic_value().into_int_value())
    }

    fn identity(&self, mode: Mode, float: bool) -> BasicValueEnum<'ctx> {
        let i64t = self.ctx.i64_type();
        let f64t = self.ctx.f64_type();
        match mode {
            Mode::Map(_) => i64t.const_zero().into(),
            Mode::Reduce(Red::Bits(BinOp::BitAnd), _) => i64t.const_all_ones().into(),
            Mode::Reduce(Red::Bits(_), _) => i64t.const_zero().into(),
            Mode::Scan(p, _) | Mode::Reduce(Red::Prim(p), _) => match (p, float) {
                (Prim::Product, true) => f64t.const_float(1.0).into(),
                (Prim::Product, false) => i64t.const_int(1, false).into(),
                (Prim::Maximum, true) => f64t.const_float(f64::NEG_INFINITY).into(),
                (Prim::Maximum, false) => i64t.const_int(i64::MIN as u64, true).into(),
                (Prim::Minimum, true) => f64t.const_float(f64::INFINITY).into(),
                (Prim::Minimum, false) => i64t.const_int(i64::MAX as u64, true).into(),
                (_, true) => f64t.const_float(0.0).into(),
                (_, false) => i64t.const_zero().into(),
            },
        }
    }

    /// acc ⊕ v, with the same semantics as the runtime's reductions.
    fn combine(&self, red: Red, float: bool, acc: BasicValueEnum<'ctx>, v: V<'ctx>) -> R<BasicValueEnum<'ctx>> {
        let b = &self.b;
        let prim = match red {
            Red::Prim(p) => p,
            Red::Bits(op) => {
                let (a, x) = (acc.into_int_value(), self.to_i64(v)?);
                return Ok(match op {
                    BinOp::BitAnd => b.build_and(a, x, "").s()?,
                    BinOp::BitOr => b.build_or(a, x, "").s()?,
                    _ => b.build_xor(a, x, "").s()?,
                }
                .into());
            }
        };
        if float {
            let a = acc.into_float_value();
            let x = self.to_f64(v)?;
            return Ok(match prim {
                Prim::Product => self.contracted(b.build_float_mul(a, x, "").s()?).into(),
                Prim::Maximum => {
                    let c = b.build_float_compare(FloatPredicate::OGT, x, a, "").s()?;
                    b.build_select(c, x, a, "").s()?
                }
                Prim::Minimum => {
                    let c = b.build_float_compare(FloatPredicate::OLT, x, a, "").s()?;
                    b.build_select(c, x, a, "").s()?
                }
                _ => self.contracted(b.build_float_add(a, x, "").s()?).into(),
            });
        }
        let a = acc.into_int_value();
        let x = self.to_i64(v)?;
        Ok(match prim {
            Prim::Product => b.build_int_mul(a, x, "").s()?.into(),
            Prim::Maximum => {
                let c = b.build_int_compare(IntPredicate::SGT, x, a, "").s()?;
                b.build_select(c, x, a, "").s()?
            }
            Prim::Minimum => {
                let c = b.build_int_compare(IntPredicate::SLT, x, a, "").s()?;
                b.build_select(c, x, a, "").s()?
            }
            _ => b.build_int_add(a, x, "").s()?.into(),
        })
    }

    fn release_plan(&self, plan: &Plan<'ctx>) -> R<()> {
        for t in &plan.temps {
            self.drop_tmp(*t)?;
        }
        Ok(())
    }

    /// Can calling any of `keys` (specialised functions) lead to recursion?
    /// Then a single call may be any amount of work.
    pub(crate) fn reaches_recursion(&mut self, keys: Vec<types::Key>) -> bool {
        // depth-first over the call graph: a function met again on the
        // current path is a cycle
        fn visit(cg: &mut Cg, k: &types::Key, path: &mut Vec<types::Key>, done: &mut Vec<types::Key>) -> bool {
            if path.contains(k) {
                return true;
            }
            if done.contains(k) {
                return false;
            }
            let Ok(spec) = cg.spec(k) else { return false };
            path.push(k.clone());
            let callees: Vec<types::Key> = spec.calls.values().cloned().collect();
            let found = callees.iter().any(|c| visit(cg, c, path, done));
            path.pop();
            done.push(k.clone());
            found
        }
        let (mut path, mut done) = (Vec::new(), Vec::new());
        keys.iter().any(|k| visit(self, k, &mut path, &mut done))
    }

    /// May one call of these be a lot of work: they reach recursion, or
    /// loop over arrays themselves (`¨`, `⍳`, scans …)? Then a fused loop
    /// over them is shared out by time (mim_par_for_timed), not by count:
    /// `⍳ 30 ¨ frame` with a million-pixel `frame` uses every core.
    pub(crate) fn reaches_heavy(&mut self, keys: Vec<types::Key>) -> bool {
        let mut seen: Vec<types::Key> = Vec::new();
        let mut todo = keys.clone();
        while let Some(k) = todo.pop() {
            if seen.contains(&k) {
                continue;
            }
            if let FnKind::User(d) = &self.p.fns[k.0].kind
                && array_work_in(|f| d.body.walk(f))
            {
                return true;
            }
            if let Ok(spec) = self.spec(&k) {
                todo.extend(spec.calls.values().cloned());
            }
            seen.push(k);
        }
        self.reaches_recursion(keys)
    }

    /// Run a map kernel `k` over `0..n` timed: the first element alone, then
    /// the rest on the thread pool (one element per task) when they would
    /// take longer than waking it costs, else here.
    fn timed_apply(&mut self, n: IntValue<'ctx>, k: FunctionValue<'ctx>, ctx: PointerValue<'ctx>) -> R<()> {
        self.call_rt("mim_par_for_timed", &[n.into(), self.fn_addr(k).into(), ctx.into()])?;
        Ok(())
    }

    /// Stops the program when `n`, a count given to `⍳`, is negative.
    fn iota_count_check(&mut self, n: IntValue<'ctx>) -> R<()> {
        if n.get_sign_extended_constant().is_some_and(|k| k >= 0) {
            return Ok(());
        }
        let f = self.cur_fn.ok_or("internal compiler error: ⍳ outside a function")?;
        let neg = self.b.build_int_compare(IntPredicate::SLT, n, self.ctx.i64_type().const_zero(), "").s()?;
        let bad = self.ctx.append_basic_block(f, "iota_negative");
        let ok = self.ctx.append_basic_block(f, "iota_count");
        self.b.build_conditional_branch(neg, bad, ok).s()?;
        self.b.position_at_end(bad);
        let m = self.global_cstr("⍳ (iota) of a negative number");
        self.call_rt("mim_panic", &[m.into()])?;
        self.b.build_unreachable().s()?;
        self.b.position_at_end(ok);
        Ok(())
    }

    /// Materialise a fusible array expression with one fused pass.
    pub(crate) fn fused_map(&mut self, e: &Expr) -> R<V<'ctx>> {
        self.fused_at.set(Some(e.span));
        self.note(e.span, "fused", "the whole chain of array operations is one loop, with no arrays in between; it is split over the cores when large, and uses SIMD where the CPU has it".into());
        let el = num_el(self.ty_of(e)).or_else(|| cplx_el(self.ty_of(e))).ok_or("internal compiler error: fused_map on a non-numeric array")?;
        // (a stack block for this map's list: taken here, so nothing the
        // tree's own computation makes can land in it)
        let stack = self.stack_out.take();
        let mut plan = Plan::default();
        let root = self.build(e, &mut plan);
        self.stack_out = stack;
        let root = root?;
        let fixed = super::fixed(self.ty_of(e)).map(|(_, len)| len);
        let r = self.map_root(root, plan, el, fixed, None);
        self.stack_out = None;
        r
    }

    /// The list of the elements `root` computes (of a length the program
    /// states: on the stack, in registers).
    fn map_root(&mut self, root: Node, plan: Plan<'ctx>, el: El, fixed: Option<u32>, over: Option<PointerValue<'ctx>>) -> R<V<'ctx>> {
        // (a stack block has room for elements of 8 bytes: complex numbers,
        // 16 each, go on the heap)
        let stack = self.stack_out.take().filter(|_| !matches!(el, El::C64 | El::C128));
        let n = self.plan_len(&plan)?;
        // elements that may each be much work: timed, then shared out
        if heavy(&root) {
            let mode = Mode::Map(el);
            let k = self.emit_kernel(&root, &plan, mode)?;
            let out = match fixed {
                Some(len) => {
                    let at = self.el_ty(el).array_type(len);
                    let buf = self.entry_alloca_ty(at.into(), "fixed")?;
                    let ctx = self.pack_ctx(&plan, &[buf.into(), self.ctx.i64_type().const_zero().into()])?;
                    self.timed_apply(n, k, ctx)?;
                    let a = self.b.build_load(at, buf, "").s()?.into_array_value();
                    V::A(a, el)
                }
                None => {
                    let out = match stack {
                        Some((buf, cap)) => self.stack_vec(buf, cap, el, n)?,
                        None => self.out_vec(el, n, over)?,
                    };
                    let data = self.data_of(out)?;
                    self.gpu_or(&root, &plan, el, n, data, |cg| {
                        let ctx = cg.pack_ctx(&plan, &[data, cg.ctx.i64_type().const_zero().into()])?;
                        cg.timed_apply(n, k, ctx)
                    })?;
                    out
                }
            };
            self.release_plan(&plan)?;
            if over.is_none() {
                self.filled_header(out, el, n)?;
            }
            return Ok(out);
        }
        // a result of known length: written to the stack, kept in registers
        if let Some(len) = fixed {
            let at = self.el_ty(el).array_type(len);
            let buf = self.entry_alloca_ty(at.into(), "fixed")?;
            let mode = Mode::Map(el);
            let n = self.ctx.i64_type().const_int(len as u64, false);
            self.inline_loop(&root, &plan, n, mode, buf.into())?;
            self.release_plan(&plan)?;
            let a = self.b.build_load(at, buf, "").s()?.into_array_value();
            return Ok(V::A(a, el));
        }
        let out = match stack {
            Some((buf, cap)) => self.stack_vec(buf, cap, el, n)?,
            None => self.out_vec(el, n, over)?,
        };
        let data = self.data_of(out)?;
        let mode = Mode::Map(el);
        self.small_or_kernel(&root, &plan, n, mode, data, |cg| {
            cg.gpu_or(&root, &plan, el, n, data, |cg| {
                let k = cg.emit_kernel(&root, &plan, mode)?;
                let ctx = cg.pack_ctx(&plan, &[data, cg.ctx.i64_type().const_zero().into()])?;
                cg.par_for(n, k, ctx)
            })?;
            Ok(None)
        })?;
        self.release_plan(&plan)?;
        if over.is_none() {
            self.filled_header(out, el, n)?;
        }
        Ok(out)
    }

    /// A list just made and filled (not one written over in place): its
    /// kind and length written again after the loop that filled it, whose
    /// calls (the cores' kernel, the releases of what it read) LLVM must
    /// take to change any memory, so the words written when it was made
    /// no longer reach its reads (see `known_header`).
    fn filled_header(&self, out: V<'ctx>, el: El, n: IntValue<'ctx>) -> R<()> {
        if let V::P(p, _) = out {
            self.known_header(p, dtype_of(el), n)?;
        }
        Ok(())
    }

    /// A list of `n` elements of `el` in the stack block `buf` (room for
    /// `cap`, see Cg::stack_block) when it fits, else on the heap: laid out
    /// as a list on the heap, its count immortal (never counted, never
    /// freed), so whatever holds it treats it as any list. A length known
    /// here decides now; else `_mimic_stack_vec` decides, a call whose
    /// result LLVM knows aliases nothing, as a new list's does (chosen
    /// inline, the pointer was a phi of two: a loop reading such a list
    /// next to one it writes, huffman's encoder, was 13% slower).
    pub(crate) fn stack_vec(&mut self, buf: PointerValue<'ctx>, cap: u64, el: El, n: IntValue<'ctx>) -> R<V<'ctx>> {
        let dt = dtype_of(el);
        match n.get_zero_extended_constant() {
            Some(k) if k <= cap => {
                self.stack_header(&self.b, buf, dt, n)?;
                Ok(V::P(buf, true))
            }
            Some(_) => self.alloc_vec(dt, n),
            None => {
                let h = self.heap()?;
                let f = self.stack_vec_fn(h.is_some());
                let i64t = self.ctx.i64_type();
                let mut args: Vec<inkwell::values::BasicMetadataValueEnum> = vec![buf.into(), i64t.const_int(cap, false).into(), self.i32c(dt), n.into()];
                if let Some(h) = h {
                    args.push(h.into());
                }
                let r = self.b.build_call(f, &args, "list").s()?.try_as_basic_value().basic().unwrap().into_pointer_value();
                self.known_header(r, dt, n)?;
                Ok(V::P(r, true))
            }
        }
    }

    /// The header of a list of `n` elements of kind `dt` written at `buf`,
    /// its count immortal.
    pub(crate) fn stack_header(&self, b: &inkwell::builder::Builder<'ctx>, buf: PointerValue<'ctx>, dt: i32, n: IntValue<'ctx>) -> R<()> {
        let (i64t, i32t, vt) = (self.ctx.i64_type(), self.ctx.i32_type(), self.val_ty());
        b.build_store(b.build_struct_gep(vt, buf, 0, "").s()?, i64t.const_int(1 << 62, false)).s()?; // MIM_IMMORTAL
        // (dtype and rank as the one word a kind's read loads: LLVM takes
        // a load's value from a store of the same width only)
        if facts_on("header") {
            let k = b.build_store(b.build_struct_gep(vt, buf, 1, "").s()?, i64t.const_int(self.kind_word(dt), false)).s()?;
            self.tbaa(k, "header")?;
        } else {
            b.build_store(b.build_struct_gep(vt, buf, 1, "").s()?, i32t.const_int(dt as u64, false)).s()?;
            b.build_store(b.build_struct_gep(vt, buf, 2, "").s()?, i32t.const_int(1, false)).s()?;
        }
        let l = b.build_store(b.build_struct_gep(vt, buf, 3, "").s()?, n).s()?;
        if facts_on("header") {
            self.tbaa(l, "header")?;
        }
        b.build_store(b.build_struct_gep(vt, buf, 4, "").s()?, self.ptr.const_null()).s()?;
        Ok(())
    }

    /// `_mimic_stack_vec(buf, cap, dt, n[, heap])`: the list in `buf` when
    /// `n <= cap`, else a new one on the heap. Not inlined, its result
    /// marked as aliasing nothing.
    fn stack_vec_fn(&self, with_heap: bool) -> inkwell::values::FunctionValue<'ctx> {
        let name = if with_heap { "_mimic_stack_vec_h" } else { "_mimic_stack_vec" };
        if let Some(f) = self.module.get_function(name) {
            return f;
        }
        let (i64t, i32t) = (self.ctx.i64_type(), self.ctx.i32_type());
        let mut params: Vec<inkwell::types::BasicMetadataTypeEnum> = vec![self.ptr.into(), i64t.into(), i32t.into(), i64t.into()];
        if with_heap {
            params.push(self.ptr.into());
        }
        let f = self.module.add_function(name, self.ptr.fn_type(&params, false), Some(inkwell::module::Linkage::Internal));
        let kind = |n: &str| inkwell::attributes::Attribute::get_named_enum_kind_id(n);
        f.add_attribute(inkwell::attributes::AttributeLoc::Return, self.ctx.create_enum_attribute(kind("noalias"), 0));
        f.add_attribute(inkwell::attributes::AttributeLoc::Function, self.ctx.create_enum_attribute(kind("noinline"), 0));
        let build = || -> R<()> {
            let b = self.ctx.create_builder();
            let (entry, on, off) = (self.ctx.append_basic_block(f, "entry"), self.ctx.append_basic_block(f, "on_stack"), self.ctx.append_basic_block(f, "on_heap"));
            let p = |k: u32| f.get_nth_param(k).unwrap();
            let (buf, cap, dt, n) = (p(0).into_pointer_value(), p(1).into_int_value(), p(2).into_int_value(), p(3).into_int_value());
            b.position_at_end(entry);
            let fits = b.build_int_compare(IntPredicate::ULE, n, cap, "fits").s()?;
            b.build_conditional_branch(fits, on, off).s()?;
            b.position_at_end(on);
            let (i64t, i32t, vt) = (self.ctx.i64_type(), self.ctx.i32_type(), self.val_ty());
            b.build_store(b.build_struct_gep(vt, buf, 0, "").s()?, i64t.const_int(1 << 62, false)).s()?; // MIM_IMMORTAL
            b.build_store(b.build_struct_gep(vt, buf, 1, "").s()?, dt).s()?;
            b.build_store(b.build_struct_gep(vt, buf, 2, "").s()?, i32t.const_int(1, false)).s()?;
            b.build_store(b.build_struct_gep(vt, buf, 3, "").s()?, n).s()?;
            b.build_store(b.build_struct_gep(vt, buf, 4, "").s()?, self.ptr.const_null()).s()?;
            b.build_return(Some(&buf)).s()?;
            b.position_at_end(off);
            let r = if with_heap {
                b.build_call(self.alloc_vec_fn(), &[p(4).into(), dt.into(), n.into()], "").s()?
            } else {
                b.build_call(self.rt("mim_alloc_vec"), &[dt.into(), n.into()], "").s()?
            };
            b.build_return(Some(&r.try_as_basic_value().basic().unwrap())).s()?;
            Ok(())
        };
        build().expect("building _mimic_stack_vec");
        f
    }

    /// The list an elementwise map writes: `over` itself when it is held
    /// once (a list the map reads element `i` of and that dies with it, see
    /// ir.rs map_over; its reference kept for the drop that follows), else
    /// a new one.
    fn out_vec(&mut self, el: El, n: IntValue<'ctx>, over: Option<PointerValue<'ctx>>) -> R<V<'ctx>> {
        let Some(p) = over else { return self.alloc_vec(dtype_of(el), n) };
        let f = self.cur_fn.ok_or("internal compiler error: a map outside a function")?;
        let (reuse, fresh, done) = (self.ctx.append_basic_block(f, "map_over"), self.ctx.append_basic_block(f, "map_new"), self.ctx.append_basic_block(f, "map_out"));
        let once = self.held_once(p)?;
        let kind = self.list_header_kind(p)?;
        let list = self.b.build_int_compare(IntPredicate::EQ, kind, self.ctx.i64_type().const_int(self.list_kind(dtype_of(el) as u64), false), "").s()?;
        let go = self.b.build_and(once, list, "").s()?;
        self.b.build_conditional_branch(go, reuse, fresh).s()?;
        self.b.position_at_end(reuse);
        self.call_rt("mim_retain", &[p.into()])?;
        let reuse_end = self.b.get_insert_block().unwrap();
        self.b.build_unconditional_branch(done).s()?;
        self.b.position_at_end(fresh);
        let q = self.alloc_vec(dtype_of(el), n)?;
        let qp = self.basic(q).into_pointer_value();
        let fresh_end = self.b.get_insert_block().unwrap();
        self.b.build_unconditional_branch(done).s()?;
        self.b.position_at_end(done);
        let phi = self.b.build_phi(self.ptr, "map_out").s()?;
        phi.add_incoming(&[(&p, reuse_end), (&qp, fresh_end)]);
        Ok(V::P(phi.as_basic_value().into_pointer_value(), true))
    }

    /// An IR tree (mimic-ir's element-by-element computation) as the
    /// engine's computation: the values it reads from `val`, lists lent.
    fn ir_node(&mut self, t: &mimic_ir::Tree, val: &dyn Fn(mimic_ir::Val) -> R<V<'ctx>>, plan: &mut Plan<'ctx>) -> R<Node> {
        use mimic_ir::Tree as T;
        Ok(match t {
            T::Leaf(v, el) => {
                let x = match val(*v)? {
                    V::P(p, true) => V::P(p, false),
                    x => x,
                };
                self.leaf(x, *el, plan)?
            }
            T::Scalar(v) => {
                let x = val(*v)?;
                // (a sized number: held wide, as the engine holds its
                // operands, narrowed where an operation on its type is)
                let x = self.widen(x)?;
                let ty = match x {
                    V::F(_) => Ty::F64,
                    _ => Ty::I64,
                };
                plan.slots.push(self.basic(x));
                Node::Scalar(plan.slots.len() - 1, ty)
            }
            T::Int(n) => Node::ConstI(*n),
            T::Float(x) => Node::ConstF(*x),
            T::Iota(v) => {
                let n = val(*v)?;
                let n = self.to_i64(n)?;
                plan.lens.push(n);
                Node::Index
            }
            T::Bin(op, a, b) => {
                let a = self.ir_node(a, val, plan)?;
                let b = self.ir_node(b, val, plan)?;
                Node::Bin(*op, Box::new(a), Box::new(b))
            }
            T::Un(op, a) => Node::Un(*op, Box::new(self.ir_node(a, val, plan)?)),
            T::Narrow(el, a) => Node::Narrow(*el, Box::new(self.ir_node(a, val, plan)?)),
            // the engine's own computation of the syntax, its variables
            // the IR's values (lent, in slots of their own)
            T::Ast { expr, uses, lazies, ctx } => {
                let mut locals = Vec::new();
                for (name, v, t) in uses {
                    let ct = super::ir::checker_ty(*t);
                    let x = val(*v)?;
                    let slot = self.entry_alloca(ct, name)?;
                    self.b.build_store(slot, self.basic(x)).s()?;
                    if let Some(r) = self.ir_elems.get(&v.0).copied() {
                        self.elem_slots.insert(slot, r);
                    }
                    if let Some(xs) = self.ir_consts.get(&v.0).cloned() {
                        self.const_slots.insert(slot, xs);
                    }
                    // a number keeps its range (range.rs), as an embedding's
                    let range = if ct == Ty::I64 { self.ir_ranges0.get(&v.0).copied() } else { None };
                    locals.push(super::Local { name: name.clone(), slot, ty: ct, owned: false, mutable: false, moves: false, range });
                }
                self.scopes.push(locals);
                let mark = self.lazies.len();
                let sunk_mark = self.sunk.len();
                self.install_lazies(lazies);
                // (in a body inlined in the IR: with that function's types)
                let saved = match *ctx {
                    0 => None,
                    k => {
                        let (fid, spec) = self.ir_inlined.get(k as usize - 1).cloned().ok_or("internal compiler error: an IR map in a body not inlined")?;
                        let s = (self.cur_spec.replace(spec), self.cur_mod, self.cur_fid);
                        self.cur_mod = self.p.fns[fid].module;
                        self.cur_fid = Some(fid);
                        Some(s)
                    }
                };
                // SAFETY: the syntax tree outlives the compile
                let node = self.build(unsafe { &**expr }, plan);
                if let Some((spec, m, f)) = saved {
                    (self.cur_spec, self.cur_mod, self.cur_fid) = (spec, m, f);
                }
                self.lazies.truncate(mark);
                self.sunk.truncate(sunk_mark);
                self.scopes.pop();
                node?
            }
        })
    }

    /// `e`, elementwise operations on matrices of numbers (`((w + w0 + gw)
    /// % 5.0 + 5.0) % 5.0 - 2.0`, each of `[f64 × _ × _]`, and numbers), or
    /// a reduction of each row of such an expression or of a transposed
    /// matrix (`(a - b) ▷ +/`, `⍉ m ▷ ⌈/`): one loop over their elements,
    /// a matrix of the first matrix's shape (or a list of a value for each
    /// row), every other matrix checked to have it (as the runtime's
    /// operator does, which made a matrix for each operation). A
    /// transposed matrix (`⍉ m`) in it is read in place at transposed
    /// indices, no transposed copy made. None where `e` is not such an
    /// expression.
    pub(crate) fn fused_matrix(&mut self, e: &Expr) -> R<Option<V<'ctx>>> {
        if !matrix_fusion() {
            return Ok(None);
        }
        // a reduction of each row
        if let ExprKind::Prim { prim: prim @ (Prim::Sum | Prim::Product | Prim::Maximum | Prim::Minimum), args } = &e.kind
            && args.len() == 1
            && let Ty::Shaped(id) = self.ty_of(&args[0])
            && types::shape_dims(id).len() == 2
            && matches!(types::shape_el(id), El::I64 | El::F64)
            && (self.matrix_ok(&args[0], types::shape_el(id)) || self.transpose_ok(&args[0], types::shape_el(id)))
        {
            let (prim, el) = (*prim, types::shape_el(id));
            self.fused_at.set(Some(e.span));
            self.note(e.span, "fused", "the operations on these matrices and the reduction of each row are one loop, with no matrix made in between; a transposed matrix is read in place; it is split over the cores when large".into());
            let mut plan = Plan::default();
            let mut mats = Vec::new();
            let inner = self.matrix_node(&args[0], el, &mut plan, &mut mats, false)?;
            let (rows, cols) = self.matrix_checks(&mats)?;
            let total: Vec<IntValue<'ctx>> = std::mem::take(&mut plan.lens);
            self.common_len(&total)?;
            if matches!(prim, Prim::Maximum | Prim::Minimum) {
                let i64t = self.ctx.i64_type();
                let none = self.b.build_int_compare(IntPredicate::EQ, cols, i64t.const_zero(), "").s()?;
                let some = self.b.build_int_compare(IntPredicate::NE, rows, i64t.const_zero(), "").s()?;
                let bad = self.b.build_and(none, some, "").s()?;
                self.panic_if(bad, "maximum/minimum of empty rows")?;
            }
            plan.slots.push(cols.into());
            let cs = plan.slots.len() - 1;
            plan.lens.push(rows);
            let root = Node::RowRed(prim, cs, el == El::F64, Box::new(inner));
            let r = self.map_root(root, plan, el, None, None)?;
            self.release_mats(&mats)?;
            return Ok(Some(r));
        }
        let Ty::Shaped(id) = self.ty_of(e) else { return Ok(None) };
        let el = types::shape_el(id);
        if types::shape_dims(id).len() != 2 || !matches!(el, El::I64 | El::F64) || !self.matrix_ok(e, el) {
            return Ok(None);
        }
        self.fused_at.set(Some(e.span));
        self.note(e.span, "fused", "the elementwise operations on these matrices are one loop, with no matrix made in between; a transposed matrix is read in place; it is split over the cores when large".into());
        let mut plan = Plan::default();
        let mut mats = Vec::new();
        let root = self.matrix_node(e, el, &mut plan, &mut mats, false)?;
        self.matrix_checks(&mats)?;
        let r = self.map_root(root, plan, el, None, None)?;
        let rp = self.basic(r).into_pointer_value();
        let (m0, t0) = mats[0];
        let t0 = self.ctx.i64_type().const_int(t0 as u64, false);
        let out = self.call_rt_ptr("mim_shape_like", &[rp.into(), m0.into(), t0.into()])?;
        self.release_mats(&mats)?;
        Ok(Some(out))
    }

    /// Every matrix of a fused matrix expression (as read: transposed or
    /// not) of the first one's shape, else the runtime's stop; that shape's
    /// rows and columns. The first matrix is kept until the result takes
    /// its shape ([`Cg::release_mats`]).
    fn matrix_checks(&mut self, mats: &[(PointerValue<'ctx>, bool)]) -> R<(IntValue<'ctx>, IntValue<'ctx>)> {
        let Some(&(m0, t0)) = mats.first() else { return Err("internal compiler error: a fused matrix expression without a matrix".into()) };
        let i64t = self.ctx.i64_type();
        for (m, t) in &mats[1..] {
            let (a, b) = (i64t.const_int(t0 as u64, false), i64t.const_int(*t as u64, false));
            self.call_rt("mim_same_shape2", &[m0.into(), a.into(), (*m).into(), b.into()])?;
        }
        self.call_rt("mim_retain", &[m0.into()])?;
        self.matrix_dims(m0, t0)
    }

    fn release_mats(&mut self, mats: &[(PointerValue<'ctx>, bool)]) -> R<()> {
        self.call_rt("mim_release", &[mats[0].0.into()])?;
        Ok(())
    }

    /// A matrix's rows and columns, as read (`t`: transposed).
    fn matrix_dims(&mut self, m: PointerValue<'ctx>, t: bool) -> R<(IntValue<'ctx>, IntValue<'ctx>)> {
        let (i32t, i64t) = (self.ctx.i32_type(), self.ctx.i64_type());
        let hdr = self.ctx.struct_type(&[i64t.into(), i32t.into(), i32t.into(), i64t.into(), self.ptr.into()], false);
        let desc = self.b.build_load(self.ptr, self.b.build_struct_gep(hdr, m, 4, "").s()?, "dims").s()?.into_pointer_value();
        let mut d = Vec::new();
        for k in 0..2u64 {
            let p = unsafe { self.b.build_in_bounds_gep(i64t, desc, &[i64t.const_int(k, false)], "").s()? };
            d.push(self.b.build_load(i64t, p, "dim").s()?.into_int_value());
        }
        Ok(if t { (d[1], d[0]) } else { (d[0], d[1]) })
    }

    /// Whether `e` (of matrices of `el`) is made of + - × ÷ % div ⌈ ⌊ and
    /// negation on matrices of `el` and numbers ([`Cg::fused_matrix`]).
    fn matrix_ok(&self, e: &Expr, el: El) -> bool {
        let side = |cg: &Self, x: &Expr| match cg.ty_of(x) {
            Ty::Shaped(id) => types::shape_dims(id).len() == 2 && types::shape_el(id) == el,
            Ty::I64 | Ty::F64 => true,
            _ => false,
        };
        match &e.kind {
            ExprKind::Binary { op, lhs, rhs } => {
                matches!(op, BinOp::Add | BinOp::Sub | BinOp::Mul | BinOp::Div | BinOp::Mod | BinOp::IntDiv | BinOp::Max | BinOp::Min)
                    && (*op != BinOp::Div || el == El::F64)
                    && side(self, lhs)
                    && side(self, rhs)
            }
            ExprKind::Unary { op: UnOp::Neg, expr } => side(self, expr),
            _ => false,
        }
    }

    /// Whether `e` is `⍉ m` of a matrix of `el`.
    fn transpose_ok(&self, e: &Expr, el: El) -> bool {
        matches!(&e.kind, ExprKind::Prim { prim: Prim::Transpose, args } if args.len() == 1
            && matches!(self.ty_of(&args[0]), Ty::Shaped(id) if types::shape_dims(id).len() == 2 && types::shape_el(id) == el))
    }

    /// The engine's computation of `x` in a fused matrix expression: its
    /// operations, a matrix read at the index (`mats`: each one read, and
    /// whether as transposed), a transposed one at the transposed index, a
    /// number once before the loop. `t`: `x` is read transposed (inside
    /// an odd number of `⍉`).
    fn matrix_node(&mut self, x: &Expr, el: El, plan: &mut Plan<'ctx>, mats: &mut Vec<(PointerValue<'ctx>, bool)>, t: bool) -> R<Node> {
        let is_mat = matches!(self.ty_of(x), Ty::Shaped(_));
        if is_mat && self.matrix_ok(x, el) {
            match &x.kind {
                ExprKind::Binary { op, lhs, rhs } => {
                    let a = self.matrix_node(lhs, el, plan, mats, t)?;
                    let b = self.matrix_node(rhs, el, plan, mats, t)?;
                    return Ok(Node::Bin(*op, Box::new(a), Box::new(b)));
                }
                ExprKind::Unary { op, expr } => {
                    let a = self.matrix_node(expr, el, plan, mats, t)?;
                    return Ok(Node::Un(*op, Box::new(a)));
                }
                _ => {}
            }
        }
        // `⍉ y`: y's element (i mod R) × C + i div R, for y of R rows and
        // C columns
        if is_mat && self.transpose_ok(x, el) {
            let ExprKind::Prim { args, .. } = &x.kind else { unreachable!() };
            let mark = mats.len();
            let inner = self.matrix_node(&args[0], el, plan, mats, !t)?;
            let (m, tm) = *mats.get(mark).ok_or("internal compiler error: a transposed matrix expression without a matrix")?;
            // (y's own rows and columns: its first matrix as y reads it)
            let (r, c) = self.matrix_dims(m, tm != !t)?;
            plan.slots.push(r.into());
            plan.slots.push(c.into());
            return Ok(Node::Trans(plan.slots.len() - 2, plan.slots.len() - 1, Box::new(inner)));
        }
        if is_mat {
            let v = self.expr(x)?;
            let v = self.boxed(v)?;
            mats.push((self.basic(v).into_pointer_value(), t));
            let (len, data) = self.vec_header_rank(v, el, 2)?;
            plan.lens.push(len);
            plan.slots.push(data);
            plan.temps.push(v);
            plan.leaf_lens.push((plan.slots.len() - 1, len));
            return Ok(Node::Leaf(plan.slots.len() - 1, el));
        }
        Ok(match &x.kind {
            ExprKind::Int(n) => Node::ConstI(*n),
            ExprKind::Float(f) => Node::ConstF(*f),
            _ => {
                let t = self.ty_of(x);
                let v = self.expr(x)?;
                plan.slots.push(self.basic(v));
                Node::Scalar(plan.slots.len() - 1, t)
            }
        })
    }

    /// The IR's map: the list of the elements `t` computes, in one loop.
    pub(crate) fn map_tree(&mut self, t: &mimic_ir::Tree, val: &dyn Fn(mimic_ir::Val) -> R<V<'ctx>>, el: El, span: mimic_syntax::Span, over: Option<PointerValue<'ctx>>) -> R<V<'ctx>> {
        // `⍳ k ¨ (b => +/ (xs == b))`: counted in one pass (count_each)
        if let mimic_ir::Tree::Ast { expr, uses, lazies, ctx: 0 } = t
            && lazies.is_empty()
            && el == El::I64
            && over.is_none()
        {
            let mut locals = Vec::new();
            for (name, v, t) in uses {
                let ct = super::ir::checker_ty(*t);
                let x = val(*v)?;
                let slot = self.entry_alloca(ct, name)?;
                self.b.build_store(slot, self.basic(x)).s()?;
                locals.push(super::Local { name: name.clone(), slot, ty: ct, owned: false, mutable: false, moves: false, range: None });
            }
            self.scopes.push(locals);
            // SAFETY: the syntax tree outlives the compile
            let r = self.count_each(unsafe { &**expr });
            self.scopes.pop();
            if let Some(r) = r? {
                return Ok(r);
            }
        }
        self.fused_at.set(Some(span));
        self.note(span, "fused", "the whole chain of array operations is one loop, with no arrays in between; it is split over the cores when large, and uses SIMD where the CPU has it".into());
        // (a stack block for this map's list: taken here, so nothing the
        // tree's own computation makes can land in it)
        let stack = self.stack_out.take();
        let mut plan = Plan::default();
        let root = self.ir_node(t, val, &mut plan)?;
        self.stack_out = stack;
        let r = self.map_root(root, plan, el, None, over);
        self.stack_out = None;
        r
    }

    /// A map whose elements go into another list (a join's piece,
    /// mimic_ir::Piece::Map): its leaves read and its length known, before
    /// that list is made ([`Cg::map_write`] then writes them).
    pub(crate) fn map_plan(&mut self, t: &mimic_ir::Tree, val: &dyn Fn(mimic_ir::Val) -> R<V<'ctx>>, span: mimic_syntax::Span) -> R<(Node, Plan<'ctx>, IntValue<'ctx>)> {
        self.fused_at.set(Some(span));
        self.note(span, "fused", "the map is one loop writing its elements straight into the list it is joined into, with no list of its own".into());
        let stack = self.stack_out.take();
        let mut plan = Plan::default();
        let root = self.ir_node(t, val, &mut plan);
        self.stack_out = stack;
        let root = root?;
        let n = self.plan_len(&plan)?;
        Ok((root, plan, n))
    }

    /// The `n` elements of a map ([`Cg::map_plan`]) written as `el` from
    /// `data` on (a place inside another list), each checked to fit.
    pub(crate) fn map_write(&mut self, root: &Node, plan: &Plan<'ctx>, el: El, n: IntValue<'ctx>, data: PointerValue<'ctx>) -> R<()> {
        let data: BasicValueEnum = data.into();
        let mode = Mode::Map(el);
        if heavy(root) {
            let k = self.emit_kernel(root, plan, mode)?;
            let ctx = self.pack_ctx(plan, &[data, self.ctx.i64_type().const_zero().into()])?;
            self.timed_apply(n, k, ctx)?;
        } else {
            self.small_or_kernel(root, plan, n, mode, data, |cg| {
                let k = cg.emit_kernel(root, plan, mode)?;
                let ctx = cg.pack_ctx(plan, &[data, cg.ctx.i64_type().const_zero().into()])?;
                cg.par_for(n, k, ctx)?;
                Ok(None)
            })?;
        }
        self.release_plan(plan)
    }

    /// A fusible list of a length the program states (`⍳ 9 ¨ f`): its
    /// `len` elements written to a stack buffer, no heap list.
    pub(crate) fn fused_to_stack(&mut self, e: &Expr, el: El, len: u32) -> R<PointerValue<'ctx>> {
        let mut plan = Plan::default();
        let root = self.build(e, &mut plan)?;
        let at = self.el_ty(el).array_type(len);
        let buf = self.entry_alloca_ty(at.into(), "stack_list")?;
        let n = self.ctx.i64_type().const_int(len as u64, false);
        self.inline_loop(&root, &plan, n, Mode::Map(el), buf.into())?;
        self.release_plan(&plan)?;
        Ok(buf)
    }

    /// `bytes::from(e)` over a fusible integer expression: one pass that
    /// writes the bytes, checking each (no list of i64 in between).
    pub(crate) fn fused_bytes(&mut self, e: &Expr) -> R<V<'ctx>> {
        self.fused_as(e, El::U8)
    }

    /// An array expression of i64 computed as a list of `el` (bytes or a
    /// sized whole number) in its one loop, each value checked to fit
    /// (`let xs: [u16] = ⍳ n ¨ f`).
    pub(crate) fn fused_as(&mut self, e: &Expr, el: El) -> R<V<'ctx>> {
        self.fused_at.set(Some(e.span));
        self.note(e.span, "fused", "the whole chain of array operations is one loop writing the bytes, with no arrays in between; it is split over the cores when large".into());
        let mut plan = Plan::default();
        let root = self.build(e, &mut plan)?;
        let n = self.plan_len(&plan)?;
        let out = self.alloc_vec(dtype_of(el), n)?;
        let data = self.data_of(out)?;
        let mode = Mode::Map(el);
        if heavy(&root) {
            let k = self.emit_kernel(&root, &plan, mode)?;
            let ctx = self.pack_ctx(&plan, &[data, self.ctx.i64_type().const_zero().into()])?;
            self.timed_apply(n, k, ctx)?;
        } else {
            self.small_or_kernel(&root, &plan, n, mode, data, |cg| {
                let k = cg.emit_kernel(&root, &plan, mode)?;
                let ctx = cg.pack_ctx(&plan, &[data, cg.ctx.i64_type().const_zero().into()])?;
                cg.par_for(n, k, ctx)?;
                Ok(None)
            })?;
        }
        self.release_plan(&plan)?;
        self.filled_header(out, el, n)?;
        Ok(out)
    }

    /// `xs ¨ f` making records (see each_obj_fusible).
    pub(crate) fn fused_each_obj(&mut self, e: &Expr) -> R<V<'ctx>> {
        self.fused_at.set(Some(e.span));
        let made = match self.ty_of(e) {
            Ty::Arr(El::Str, _) => "strings",
            Ty::Arr(El::Rows(_), _) => "lists",
            Ty::Arr(El::Tup(_), _) => "tuples",
            _ => "records",
        };
        self.note(e.span, "fused", format!("`¨` building {made} is one loop, with no arrays in between; it is split over the cores when large, and uses SIMD where the CPU has it"));
        let Ty::Arr(el @ (El::Obj(_) | El::Str | El::Tup(_) | El::Rows(_)), _) = self.ty_of(e) else { return Err("internal compiler error: not a list of records".into()) };
        let mut plan = Plan::default();
        let root = self.build(e, &mut plan)?;
        let n = self.plan_len(&plan)?;
        // records stored flat, where the IR asked (`ir.rs`: a list only
        // `¨`s read): their fields one after another, no record each
        if self.recs_out == Some(id(e))
            && let El::Obj(oid) = el
            && let Some(nf) = self.recs_fields(types::obj_tid(oid))
        {
            let desc = self.desc(types::obj_tid(oid), None);
            let i64t = self.ctx.i64_type();
            let nf_v = i64t.const_int(nf, false);
            let f = self.recs_fn("mim_recs_new", &[self.ptr.into(), i64t.into()], Some(self.ptr.into()));
            let out = self.b.build_call(f, &[desc.into(), n.into()], "recs").s()?.try_as_basic_value().basic().unwrap().into_pointer_value();
            let _ = nf_v;
            let data = self.data_of(V::P(out, true))?;
            let mode = Mode::Map(el);
            let saved = self.recs_store.replace(nf);
            // (the function's version writing each record into its place)
            let into = self.recs_into_fn.take().filter(|(fname, _)| matches!(&root, Node::Apply { f, split: None, depth: false, .. } if f == fname)).map(|(_, g)| (g, nf));
            let saved_into = std::mem::replace(&mut self.recs_into, into);
            let k = self.emit_kernel(&root, &plan, mode);
            self.recs_into = saved_into;
            self.recs_store = saved;
            let k = k?;
            let ctx = self.pack_ctx(&plan, &[data, i64t.const_zero().into()])?;
            if heavy(&root) {
                self.timed_apply(n, k, ctx)?;
            } else {
                self.par_for(n, k, ctx)?;
            }
            self.release_plan(&plan)?;
            self.recs_made = true;
            return Ok(V::P(out, true));
        }
        if let Some(r) = self.each_obj_over(e, el, &root, &plan, n)? {
            return Ok(r);
        }
        let out = self.alloc_vec(4, n)?; // MIM_BOXED: a list of handles
        let data = self.data_of(out)?;
        let mode = Mode::Map(el);
        let k = self.emit_kernel(&root, &plan, mode)?;
        let ctx = self.pack_ctx(&plan, &[data, self.ctx.i64_type().const_zero().into()])?;
        // a few rows (a sudoku's 9, `⍳ 9 ¨ (r => ⍳ 9 ¨ …)`), each a short
        // list made with no recursion: run here, not timed for the pool
        let few = n.get_sign_extended_constant().is_some_and(|c| (0..=16).contains(&c));
        if few && matches!(el, El::Rows(_)) && !self.each_recurses(e) {
            self.b.build_call(k, &[ctx.into(), self.ctx.i64_type().const_zero().into(), n.into()], "").s()?;
        } else if heavy(&root) {
            self.timed_apply(n, k, ctx)?;
        } else {
            self.par_for(n, k, ctx)?;
        }
        self.release_plan(&plan)?;
        Ok(out)
    }

    /// `ps ¨ f` at the last use of a list of flat records held here, `f`
    /// making records of the same kind: when the list is held once, each
    /// new record is written over the one it was made from (when that one
    /// is held once too), and the list is the result. A simulation's step
    /// (`ps ▷ evolve(n, ps => ps ¨ move)`) then neither makes nor frees a
    /// record. Else (None) the map makes a new list.
    fn each_obj_over(&mut self, e: &Expr, el: El, root: &Node, plan: &Plan<'ctx>, n: IntValue<'ctx>) -> R<Option<V<'ctx>>> {
        let ExprKind::Prim { args, .. } = &e.kind else { return Ok(None) };
        let El::Obj(oid) = el else { return Ok(None) };
        let tid = types::obj_tid(oid);
        let fields = self.flat(Ty::of_el(el)).map(|f| f.len()).unwrap_or(0);
        let same = matches!(self.ty_of(&args[0]), Ty::Arr(a, _) if a == el);
        let over_list = matches!(root, Node::Apply { arg, .. } if matches!(**arg, Node::LeafObj(0)));
        if !self.in_place_ok() || !self.heap_ok() || fields == 0 || !same || !over_list || plan.temps.len() != 1 || !(0..fields).all(|i| self.raw_field(tid, None, i).is_some()) {
            return Ok(None);
        }
        let V::P(list, true) = plan.temps[0] else { return Ok(None) };
        let i64t = self.ctx.i64_type();
        let f = self.cur_fn.ok_or("internal compiler error: a map outside a function")?;
        let rc = self.b.build_load(i64t, self.b.build_struct_gep(self.val_ty(), list, 0, "").s()?, "rc").s()?;
        inkwell::values::BasicValue::as_instruction_value(&rc).unwrap().set_atomic_ordering(inkwell::AtomicOrdering::Acquire).map_err(|e| e.to_string())?;
        let once = self.b.build_int_compare(IntPredicate::EQ, rc.into_int_value(), i64t.const_int(1, false), "").s()?;
        let (over, fresh, join) = (self.ctx.append_basic_block(f, "map_over"), self.ctx.append_basic_block(f, "map_new"), self.ctx.append_basic_block(f, "map_done"));
        self.b.build_conditional_branch(once, over, fresh).s()?;
        let mode = Mode::Map(el);
        // held once: the kernel writes into the list itself
        self.b.position_at_end(over);
        self.reuse_obj = true;
        let k = self.emit_kernel(root, plan, mode);
        self.reuse_obj = false;
        let k = k?;
        let ctx = self.pack_ctx(plan, &[plan.slots[0], i64t.const_zero().into()])?;
        if heavy(root) {
            self.timed_apply(n, k, ctx)?;
        } else {
            self.par_for(n, k, ctx)?;
        }
        let over_end = self.b.get_insert_block().unwrap();
        self.b.build_unconditional_branch(join).s()?;
        // shared: a new list, the old one let go
        self.b.position_at_end(fresh);
        let out = self.alloc_vec(4, n)?;
        let data = self.data_of(out)?;
        let k = self.emit_kernel(root, plan, mode)?;
        let ctx = self.pack_ctx(plan, &[data, i64t.const_zero().into()])?;
        if heavy(root) {
            self.timed_apply(n, k, ctx)?;
        } else {
            self.par_for(n, k, ctx)?;
        }
        self.release_plan(plan)?;
        let fresh_end = self.b.get_insert_block().unwrap();
        self.b.build_unconditional_branch(join).s()?;
        self.b.position_at_end(join);
        let phi = self.b.build_phi(self.ptr, "mapped").s()?;
        let V::P(outp, _) = out else { return Err("internal compiler error: a list not on the heap".into()) };
        phi.add_incoming(&[(&list, over_end), (&outp, fresh_end)]);
        Ok(Some(V::P(phi.as_basic_value().into_pointer_value(), true)))
    }

    /// Bytes per element of a kernel's vector.
    fn el_bytes(el: El) -> u64 {
        match el {
            El::F32 | El::I32 => 4,
            El::Bool | El::U8 => 1,
            El::C128 => 16,
            El::Int(k) => k.bits() as u64 / 8,
            _ => 8,
        }
    }

    /// A map into `data` (n elements of `el`): on the GPU when the runtime
    /// wants it there (gpu.rs; macOS), else `cpu`.
    /// Are GPU kernels made in this build? (macOS, optimised.) The GPU
    /// never fuses a multiply and an add: its results are those of
    /// --strict-math exactly.
    pub(crate) fn gpu_wanted(&self) -> bool {
        let triple = self.module.get_triple().as_str().to_string_lossy().into_owned();
        let mac = triple.contains("apple") && (triple.contains("macos") || triple.contains("darwin")) && !triple.contains("macabi");
        mac && self.opt_level >= 2
    }

    fn gpu_or(&mut self, root: &Node, plan: &Plan<'ctx>, el: El, n: IntValue<'ctx>, data: BasicValueEnum<'ctx>, cpu: impl FnOnce(&mut Self) -> R<()>) -> R<()> {
        let gk = if self.gpu_wanted() { gpu::map_kernel(root, el, plan.slots.len()) } else { None };
        let Some(gk) = gk else {
            // (why not: for `mimic why`, a note but no label)
            if self.gpu_wanted()
                && let Some(sp) = self.fused_at.get()
            {
                self.note(sp, "cpu", format!("on the CPU cores, not the GPU: {}", gpu::why_not(root, el)));
            }
            return cpu(self);
        };
        if let Some(sp) = self.fused_at.get() {
            self.note(sp, "gpu", "also compiled for the GPU (Metal): it runs there when the arrays are large enough to pay for the copy, on the CPU otherwise".into());
        }
        let i64t = self.ctx.i64_type();
        let i32t = self.ctx.i32_type();
        let f = self.cur_fn.unwrap();
        let (gb, cb, done) = (self.ctx.append_basic_block(f, "gpu"), self.ctx.append_basic_block(f, "cpu"), self.ctx.append_basic_block(f, "gpu_done"));
        let wants = self.call_rt("mim_gpu_wants", &[n.into(), i64t.const_int(gk.cost as u64, false).into()])?.unwrap().into_int_value();
        let mut w = self.b.build_int_compare(IntPredicate::NE, wants, i32t.const_zero(), "").s()?;
        // divisors the CPU would check: anything doubtful stays there
        for s in &gk.guards {
            let v = plan.slots[*s].into_int_value();
            let v = if v.get_type().get_bit_width() < 64 { self.b.build_int_s_extend(v, i64t, "").s()? } else { v };
            let nz = self.b.build_int_compare(IntPredicate::NE, v, i64t.const_zero(), "").s()?;
            let nm = self.b.build_int_compare(IntPredicate::NE, v, i64t.const_all_ones(), "").s()?;
            w = self.b.build_and(w, nz, "").s()?;
            w = self.b.build_and(w, nm, "").s()?;
        }
        self.b.build_conditional_branch(w, gb, cb).s()?;
        self.b.position_at_end(gb);
        let nb = gk.bufs.len() as u32;
        let ins_ty = self.ptr.array_type(nb.max(1));
        let ins = self.entry_array_of(ins_ty)?;
        let bytes_ty = i64t.array_type(nb.max(1));
        let bytes = self.entry_array_of(bytes_ty)?;
        for (k, (slot, lel)) in gk.bufs.iter().enumerate() {
            let at = |cg: &Self, ty: inkwell::types::ArrayType<'ctx>, base: PointerValue<'ctx>| unsafe { cg.b.build_in_bounds_gep(ty, base, &[i64t.const_zero(), i64t.const_int(k as u64, false)], "") };
            let p = at(self, ins_ty, ins).s()?;
            self.b.build_store(p, plan.slots[*slot]).s()?;
            let len = plan.leaf_lens.iter().find(|(s, _)| s == slot).map(|(_, l)| *l).ok_or("internal compiler error: GPU leaf without a length")?;
            let sz = self.b.build_int_mul(len, i64t.const_int(Self::el_bytes(*lel), false), "").s()?;
            let p = at(self, bytes_ty, bytes).s()?;
            self.b.build_store(p, sz).s()?;
        }
        let na = plan.slots.len() as u32;
        let args_ty = i64t.array_type(na.max(1));
        let args = self.entry_array_of(args_ty)?;
        for (s, a) in gk.args.iter().enumerate() {
            let v: IntValue = match a {
                gpu::Arg::None => continue,
                gpu::Arg::Raw => {
                    let v = plan.slots[s].into_int_value();
                    match v.get_type().get_bit_width() {
                        1 => self.b.build_int_z_extend(v, i64t, "").s()?,
                        64 => v,
                        _ => self.b.build_int_s_extend(v, i64t, "").s()?,
                    }
                }
                gpu::Arg::F32 => {
                    let d = plan.slots[s].into_float_value();
                    let f = if d.get_type() == self.ctx.f32_type() { d } else { self.b.build_float_trunc(d, self.ctx.f32_type(), "").s()? };
                    let bits = self.b.build_bit_cast(f, i32t, "").s()?.into_int_value();
                    self.b.build_int_z_extend(bits, i64t, "").s()?
                }
            };
            let p = unsafe { self.b.build_in_bounds_gep(args_ty, args, &[i64t.const_zero(), i64t.const_int(s as u64, false)], "").s()? };
            self.b.build_store(p, v).s()?;
        }
        let src = self.cstring(&gk.src)?;
        let out_bytes = self.b.build_int_mul(n, i64t.const_int(Self::el_bytes(el), false), "").s()?;
        let ok = self
            .call_rt("mim_gpu_run", &[src.into(), n.into(), i32t.const_int(nb as u64, false).into(), ins.into(), bytes.into(), args.into(), i32t.const_int(na as u64, false).into(), data.into(), out_bytes.into()])?
            .unwrap()
            .into_int_value();
        let ok = self.b.build_int_compare(IntPredicate::NE, ok, i32t.const_zero(), "").s()?;
        self.b.build_conditional_branch(ok, done, cb).s()?;
        self.b.position_at_end(cb);
        cpu(self)?;
        self.b.build_unconditional_branch(done).s()?;
        self.b.position_at_end(done);
        Ok(())
    }

    /// Small loops (up to SMALL_LOOP elements) run inline in the calling
    /// function: no kernel, no context, nothing between the iterations, so
    /// LLVM can unroll them and keep values in registers. Larger ones run
    /// `kernel`. A known length picks one; an unknown one branches.
    /// Returns the reduction's result (None for a map).
    fn small_or_kernel(
        &mut self,
        root: &Node,
        plan: &Plan<'ctx>,
        n: IntValue<'ctx>,
        mode: Mode,
        out: BasicValueEnum<'ctx>,
        kernel: impl FnOnce(&mut Self) -> R<Option<V<'ctx>>>,
    ) -> R<Option<V<'ctx>>> {
        const SMALL_LOOP: u64 = 64;
        match n.get_sign_extended_constant() {
            Some(c) if c >= 0 && (c as u64) <= SMALL_LOOP => return self.inline_loop(root, plan, n, mode, out),
            Some(_) => return kernel(self),
            None => {}
        }
        let i64t = self.ctx.i64_type();
        let f = self.cur_fn.unwrap();
        let small = self.b.build_int_compare(IntPredicate::ULE, n, i64t.const_int(SMALL_LOOP, false), "").s()?;
        let a = self.ctx.append_basic_block(f, "small");
        let k = self.ctx.append_basic_block(f, "large");
        let j = self.ctx.append_basic_block(f, "fused_done");
        self.b.build_conditional_branch(small, a, k).s()?;
        self.b.position_at_end(a);
        let va = self.inline_loop(root, plan, n, mode, out)?;
        let a_end = self.b.get_insert_block().unwrap();
        self.b.build_unconditional_branch(j).s()?;
        self.b.position_at_end(k);
        let vk = kernel(self)?;
        let k_end = self.b.get_insert_block().unwrap();
        self.b.build_unconditional_branch(j).s()?;
        self.b.position_at_end(j);
        Ok(match (va, vk) {
            (Some(x), Some(y)) => {
                let bx = self.basic(x);
                let phi = self.b.build_phi(bx.get_type(), "red").s()?;
                phi.add_incoming(&[(&bx, a_end), (&self.basic(y), k_end)]);
                let r = phi.as_basic_value();
                Some(if r.is_float_value() { V::F(r.into_float_value()) } else { V::I(r.into_int_value()) })
            }
            _ => None,
        })
    }

    /// Ask LLVM to unroll the loop whose back edge is `br` completely
    /// (`!llvm.loop !{self, !{"llvm.loop.unroll.full"}}`: a self-referential
    /// node, built through LLVM's C API).
    fn unroll_fully(&self, br: inkwell::values::InstructionValue<'ctx>) {
        use inkwell::values::AsValueRef;
        use std::ffi::c_void;
        unsafe extern "C" {
            fn LLVMMDStringInContext2(c: *mut c_void, s: *const std::ffi::c_char, n: usize) -> *mut c_void;
            fn LLVMMDNodeInContext2(c: *mut c_void, mds: *mut *mut c_void, n: usize) -> *mut c_void;
            fn LLVMTemporaryMDNode(c: *mut c_void, mds: *mut *mut c_void, n: usize) -> *mut c_void;
            fn LLVMMetadataReplaceAllUsesWith(tmp: *mut c_void, md: *mut c_void);
            fn LLVMMetadataAsValue(c: *mut c_void, md: *mut c_void) -> *mut c_void;
            fn LLVMSetMetadata(v: *mut c_void, kind: u32, md: *mut c_void);
        }
        let c = self.ctx.raw() as *mut c_void;
        let kind = self.ctx.get_kind_id("llvm.loop");
        let name = "llvm.loop.unroll.full";
        unsafe {
            let s = LLVMMDStringInContext2(c, name.as_ptr() as *const _, name.len());
            let mut ops = [s];
            let full = LLVMMDNodeInContext2(c, ops.as_mut_ptr(), 1);
            let tmp = LLVMTemporaryMDNode(c, std::ptr::null_mut(), 0);
            let mut ops = [tmp, full];
            let node = LLVMMDNodeInContext2(c, ops.as_mut_ptr(), 2);
            LLVMMetadataReplaceAllUsesWith(tmp, node);
            LLVMSetMetadata(br.as_value_ref() as *mut c_void, kind, LLVMMetadataAsValue(c, node));
        }
    }

    /// out[i] = v, for a map's output of element type `el`.
    fn store_elem(&mut self, out: BasicValueEnum<'ctx>, el: El, i: IntValue<'ctx>, v: V<'ctx>) -> R<()> {
        let i64t = self.ctx.i64_type();
        let base = out.into_pointer_value();
        match el {
            El::F64 => {
                let p = unsafe { self.b.build_in_bounds_gep(self.ctx.f64_type(), base, &[i], "").s()? };
                let st = self.b.build_store(p, self.to_f64(v)?).s()?;
                self.tbaa(st, "elem")?;
            }
            El::C128 | El::C64 => {
                let (re, im) = self.cplx_parts(v)?;
                let k = self.b.build_int_nuw_mul(i, i64t.const_int(2, false), "").s()?;
                for (d, x) in [re, im].into_iter().enumerate() {
                    let at = self.b.build_int_nuw_add(k, i64t.const_int(d as u64, false), "").s()?;
                    let st = if el == El::C64 {
                        let p = unsafe { self.b.build_in_bounds_gep(self.ctx.f32_type(), base, &[at], "").s()? };
                        self.b.build_store(p, self.b.build_float_trunc(x, self.ctx.f32_type(), "").s()?).s()?
                    } else {
                        let p = unsafe { self.b.build_in_bounds_gep(self.ctx.f64_type(), base, &[at], "").s()? };
                        self.b.build_store(p, x).s()?
                    };
                    self.tbaa(st, "elem")?;
                }
            }
            El::F32 => {
                let p = unsafe { self.b.build_in_bounds_gep(self.ctx.f32_type(), base, &[i], "").s()? };
                let d = self.to_f64(v)?;
                let st = self.b.build_store(p, self.b.build_float_trunc(d, self.ctx.f32_type(), "").s()?).s()?;
                self.tbaa(st, "elem")?;
            }
            El::I32 | El::Int(_) => {
                let k = el.int_k().unwrap();
                let t = self.int_ty(k);
                let n = self.to_i64(v)?;
                let x = self.trunc_int(n, k)?;
                // (a sized type other than i32 and u64: a value it cannot
                // hold stops the program, as a conversion does; a value
                // computed in the type is one, which LLVM sees)
                if el != El::I32 && k != types::Ik::U64 {
                    let back = self.ext_int(x, k)?;
                    let bad = self.b.build_int_compare(IntPredicate::NE, back, n, "").s()?;
                    let f = self.cur_fn.unwrap();
                    let fail = self.ctx.append_basic_block(f, "int_range");
                    let ok = self.ctx.append_basic_block(f, "int_ok");
                    self.b.build_conditional_branch(bad, fail, ok).s()?;
                    self.b.position_at_end(fail);
                    let b = self.call_rt_ptr("mim_int", &[n.into()])?;
                    self.call_rt("mim_scalar_as", &[self.basic(b).into(), self.i32c(k.dtype())])?;
                    self.b.build_unreachable().s()?;
                    self.b.position_at_end(ok);
                }
                let p = unsafe { self.b.build_in_bounds_gep(t, base, &[i], "").s()? };
                let st = self.b.build_store(p, x).s()?;
                self.tbaa(st, "elem")?;
            }
            El::Bool => {
                let p = unsafe { self.b.build_in_bounds_gep(self.ctx.i8_type(), base, &[i], "").s()? };
                let t = self.truth(v)?;
                let st = self.b.build_store(p, self.b.build_int_z_extend(t, self.ctx.i8_type(), "").s()?).s()?;
                self.tbaa(st, "elem")?;
            }
            // a byte (bytes::from): 0 … 255, else the program stops
            // (proven so: stored as it is)
            El::U8 if self.bytes_known && !mimic_ir::verify_opt() => {
                let n = self.to_i64(v)?;
                let p = unsafe { self.b.build_in_bounds_gep(self.ctx.i8_type(), base, &[i], "").s()? };
                let st = self.b.build_store(p, self.b.build_int_truncate(n, self.ctx.i8_type(), "").s()?).s()?;
                self.tbaa(st, "elem")?;
            }
            // (`--verify-opt`: proven, and checked all the same, a wrong
            // proof named where it fails)
            El::U8 if self.bytes_known => {
                let n = self.to_i64(v)?;
                let bad = self.b.build_int_compare(IntPredicate::UGT, n, i64t.const_int(255, false), "").s()?;
                self.verify_fail_if(bad, "byte narrowing: a map's result the compiler proved a byte (0 … 255), stored as one, is not one")?;
                let p = unsafe { self.b.build_in_bounds_gep(self.ctx.i8_type(), base, &[i], "").s()? };
                let st = self.b.build_store(p, self.b.build_int_truncate(n, self.ctx.i8_type(), "").s()?).s()?;
                self.tbaa(st, "elem")?;
            }
            El::U8 => {
                let n = self.to_i64(v)?;
                let bad = self.b.build_int_compare(IntPredicate::UGT, n, i64t.const_int(255, false), "").s()?;
                let f = self.cur_fn.unwrap();
                let fail = self.ctx.append_basic_block(f, "not_byte");
                let ok = self.ctx.append_basic_block(f, "byte");
                self.b.build_conditional_branch(bad, fail, ok).s()?;
                self.b.position_at_end(fail);
                self.call_rt("mim_byte_fail", &[n.into(), i.into()])?;
                self.b.build_unreachable().s()?;
                self.b.position_at_end(ok);
                let p = unsafe { self.b.build_in_bounds_gep(self.ctx.i8_type(), base, &[i], "").s()? };
                let st = self.b.build_store(p, self.b.build_int_truncate(n, self.ctx.i8_type(), "").s()?).s()?;
                self.tbaa(st, "elem")?;
            }
            // a record, a string or a row: the list takes a reference of its own
            // written over the record it was made from (each_obj_over): in
            // place when that one is held once, else it is let go
            El::Obj(oid) if self.reuse_obj => {
                let p = unsafe { self.b.build_in_bounds_gep(self.ptr, base, &[i], "").s()? };
                let old = self.b.build_load(self.ptr, p, "old").s()?.into_pointer_value();
                let f = self.cur_fn.unwrap();
                if let V::R(r, _) = v {
                    let tid = types::obj_tid(oid);
                    let rc = self.b.build_load(i64t, self.b.build_struct_gep(self.val_ty(), old, 0, "").s()?, "rc").s()?;
                    inkwell::values::BasicValue::as_instruction_value(&rc).unwrap().set_atomic_ordering(inkwell::AtomicOrdering::Acquire).map_err(|e| e.to_string())?;
                    let once = self.b.build_int_compare(IntPredicate::EQ, rc.into_int_value(), i64t.const_int(1, false), "").s()?;
                    let (inplace, fresh, done) = (self.ctx.append_basic_block(f, "rec_over"), self.ctx.append_basic_block(f, "rec_new"), self.ctx.append_basic_block(f, "rec_done"));
                    self.b.build_conditional_branch(once, inplace, fresh).s()?;
                    self.b.position_at_end(inplace);
                    let fields = unsafe { self.b.build_in_bounds_gep(self.val_ty(), old, &[self.ctx.i32_type().const_int(1, false)], "fields").s()? };
                    let fts = self.flat(Ty::Obj(oid)).ok_or("internal compiler error: not a flat record")?;
                    for (k, ft) in fts.iter().enumerate() {
                        let el = self.raw_field(tid, None, k).ok_or("internal compiler error: a field not raw")?;
                        let x = self.b.build_extract_value(r, k as u32, "").s()?;
                        let fp = unsafe { self.b.build_in_bounds_gep(self.ptr, fields, &[i64t.const_int(k as u64, false)], "").s()? };
                        self.store_raw(fp, self.val_of(x, *ft, false), el)?;
                    }
                    self.b.build_unconditional_branch(done).s()?;
                    self.b.position_at_end(fresh);
                    let b = self.own(self.boxed(v)?)?;
                    let st = self.b.build_store(p, self.basic(b)).s()?;
                    self.tbaa(st, "elem")?;
                    self.release(old)?;
                    self.b.build_unconditional_branch(done).s()?;
                    self.b.position_at_end(done);
                } else {
                    let b = self.own(self.boxed(v)?)?;
                    let st = self.b.build_store(p, self.basic(b)).s()?;
                    self.tbaa(st, "elem")?;
                    self.release(old)?;
                }
            }
            // a record into records stored flat: its fields there
            // (fields moved over, and the record's block, held once, back to
            // its free list here: no call for each)
            El::Obj(_) if let Some(nf) = self.recs_store => {
                let b = self.boxed(v)?;
                let b = self.own(b)?;
                let r = self.basic(b).into_pointer_value();
                let f = self.cur_fn.ok_or("internal compiler error: a store outside a function")?;
                let fields = unsafe { self.b.build_in_bounds_gep(self.val_ty(), r, &[self.ctx.i32_type().const_int(1, false)], "fields").s()? };
                let at = self.b.build_int_mul(i, i64t.const_int(nf, false), "").s()?;
                for k in 0..nf {
                    let x = self.b.build_load(i64t, unsafe { self.b.build_in_bounds_gep(i64t, fields, &[i64t.const_int(k, false)], "").s()? }, "").s()?;
                    let d = unsafe { self.b.build_in_bounds_gep(i64t, base, &[self.b.build_int_add(at, i64t.const_int(k, false), "").s()?], "").s()? };
                    self.b.build_store(d, x).s()?;
                }
                let rc = self.b.build_load(i64t, self.b.build_struct_gep(self.val_ty(), r, 0, "").s()?, "rc").s()?;
                inkwell::values::BasicValue::as_instruction_value(&rc).unwrap().set_atomic_ordering(inkwell::AtomicOrdering::Acquire).map_err(|e| e.to_string())?;
                let once = self.b.build_int_compare(IntPredicate::EQ, rc.into_int_value(), i64t.const_int(1, false), "").s()?;
                let (free_bb, shared_bb, done) = (self.ctx.append_basic_block(f, "recs_free"), self.ctx.append_basic_block(f, "recs_shared"), self.ctx.append_basic_block(f, "recs_done"));
                self.b.build_conditional_branch(once, free_bb, shared_bb).s()?;
                self.b.position_at_end(free_bb);
                self.free_shell(r, nf)?;
                self.b.build_unconditional_branch(done).s()?;
                // (held elsewhere too: its handles retained, it let go)
                self.b.position_at_end(shared_bb);
                let pf = self.recs_fn("mim_recs_put", &[self.ptr.into(), i64t.into(), i64t.into(), self.ptr.into()], None);
                self.b.build_call(pf, &[base.into(), i.into(), i64t.const_int(nf, false).into(), r.into()], "").s()?;
                self.b.build_unconditional_branch(done).s()?;
                self.b.position_at_end(done);
            }
            El::Obj(_) | El::Str | El::Tup(_) | El::Rows(_) => {
                let p = unsafe { self.b.build_in_bounds_gep(self.ptr, base, &[i], "").s()? };
                let b = self.boxed(v)?;
                let b = self.own(b)?;
                let st = self.b.build_store(p, self.basic(b)).s()?;
                self.tbaa(st, "handle")?;
            }
            _ => {
                let p = unsafe { self.b.build_in_bounds_gep(i64t, base, &[i], "").s()? };
                let st = self.b.build_store(p, self.to_i64(v)?).s()?;
                self.tbaa(st, "elem")?;
            }
        }
        Ok(())
    }

    /// The loop itself, in the current function, over `0..n`.
    fn inline_loop(&mut self, root: &Node, plan: &Plan<'ctx>, n: IntValue<'ctx>, mode: Mode, out: BasicValueEnum<'ctx>) -> R<Option<V<'ctx>>> {
        let i64t = self.ctx.i64_type();
        let f = self.cur_fn.unwrap();
        let float = match mode {
            Mode::Reduce(_, fl) => fl,
            _ => false,
        };
        let acc_ty: BasicTypeEnum = if float { self.ctx.f64_type().into() } else { i64t.into() };
        let pre = self.b.get_insert_block().unwrap();
        let body = self.ctx.append_basic_block(f, "sm_body");
        let done = self.ctx.append_basic_block(f, "sm_done");
        let none = self.b.build_int_compare(IntPredicate::SLE, n, i64t.const_zero(), "").s()?;
        self.b.build_conditional_branch(none, done, body).s()?;
        self.b.position_at_end(body);
        let iphi = self.b.build_phi(i64t, "si").s()?;
        let aphi = self.b.build_phi(acc_ty, "sacc").s()?;
        let i = iphi.as_basic_value().into_int_value();
        let slots = plan.slots.clone();
        let v = self.eval_node(root, i, &slots)?;
        let acc = aphi.as_basic_value();
        let next: BasicValueEnum = match mode {
            Mode::Map(el) => {
                // (each value proven a byte: stored as it is, as a kernel's)
                let proven = self.bytes_known || bytes_proven(root, mode);
                let known = std::mem::replace(&mut self.bytes_known, proven);
                let r = self.store_elem(out, el, i, v);
                self.bytes_known = known;
                r?;
                acc
            }
            Mode::Reduce(red, _) => self.combine(red, float, acc, v)?,
            Mode::Scan(..) => return Err("internal compiler error: inline scan".into()),
        };
        let i1 = self.b.build_int_add(i, i64t.const_int(1, false), "").s()?;
        let more = self.b.build_int_compare(IntPredicate::SLT, i1, n, "").s()?;
        let latch = self.b.get_insert_block().unwrap();
        let back = self.b.build_conditional_branch(more, body, done).s()?;
        // a short loop of known length: LLVM writes it out once everything is
        // inlined (indices become constants, element choices fold away)
        if n.get_sign_extended_constant().is_some_and(|c| (0..=32).contains(&c)) {
            self.unroll_fully(back);
        }
        let ident = self.identity(mode, float);
        iphi.add_incoming(&[(&i64t.const_zero(), pre), (&i1, latch)]);
        aphi.add_incoming(&[(&ident, pre), (&next, latch)]);
        self.b.position_at_end(done);
        let r = self.b.build_phi(acc_ty, "sred").s()?;
        r.add_incoming(&[(&ident, pre), (&next, latch)]);
        Ok(match mode {
            Mode::Reduce(..) => {
                let r = r.as_basic_value();
                Some(if float { V::F(r.into_float_value()) } else { V::I(r.into_int_value()) })
            }
            _ => None,
        })
    }

    /// `xs ⌿ mask` with numbers on the left, truth values on the right, and
    /// at least one side an expression to fuse: counted, then filled, from
    /// one evaluation of each side's parts (no mask or values list built).
    /// Not when a side calls a function: the fused loop evaluates each side
    /// twice (count, then fill) on one core, so a mask like `ns ¨ prime`
    /// took 12 times as long as building it once with `¨`, in parallel.
    /// Counts (integers) on the right: [`Self::fused_replicate`].
    pub(crate) fn keep_list_fusible(&self, e: &Expr) -> bool {
        let ExprKind::Prim { prim: Prim::Keep, args } = &e.kind else { return false };
        args.len() == 2
            && matches!(num_el(self.ty_of(&args[0])), Some(El::I64 | El::F64))
            && matches!(num_el(self.ty_of(&args[1])), Some(El::Bool | El::I64))
            && (self.is_fae(&args[0])
                || self.is_fae(&args[1])
                // (by counts, two lists too: written in place by an inline loop)
                || num_el(self.ty_of(&args[1])) == Some(El::I64) && self.is_vec_operand(&args[0]) && self.is_vec_operand(&args[1]))
            && num_el(self.ty_of(e)).is_some()
            && !args.iter().any(calls)
    }

    pub(crate) fn fused_keep_list(&mut self, e: &Expr) -> R<V<'ctx>> {
        if let ExprKind::Prim { args, .. } = &e.kind
            && num_el(self.ty_of(&args[1])) == Some(El::I64)
        {
            return self.fused_replicate(e);
        }
        /// Whether reading the element can never stop the program (no
        /// division, remainder, shift nor call): safe to compute for
        /// elements the mask drops.
        fn cannot_fail(n: &Node) -> bool {
            match n {
                Node::Index | Node::Offset(_) | Node::Leaf(..) | Node::Scalar(..) | Node::ConstI(_) | Node::ConstF(_) => true,
                Node::Bin(op, a, b) => {
                    !matches!(op, BinOp::Div | BinOp::Mod | BinOp::IntDiv | BinOp::Shl | BinOp::Shr | BinOp::UShr) && cannot_fail(a) && cannot_fail(b)
                }
                Node::Un(_, a) => cannot_fail(a),
                _ => false,
            }
        }
        self.fused_at.set(Some(e.span));
        self.note(e.span, "fused", "filtering is fused into one loop, with no arrays in between; it is split over the cores when large, and uses SIMD where the CPU has it".into());
        let ExprKind::Prim { args, .. } = &e.kind else { return Err("internal compiler error: not a keep".into()) };
        let el = num_el(self.ty_of(e)).ok_or("internal compiler error: keep of non-numbers")?;
        let i64t = self.ctx.i64_type();
        let mut plan = Plan::default();
        let xs = self.operand(&args[0], &mut plan)?;
        let lx = self.common_len(&plan.lens)?;
        let k = plan.lens.len();
        let m = self.operand(&args[1], &mut plan)?;
        let lm = self.common_len(&plan.lens[k..])?;
        let ne = self.b.build_int_compare(IntPredicate::NE, lx, lm, "").s()?;
        self.panic_if(ne, "⌿ (keep): length mismatch")?;
        if keep_blocks() {
            let out = self.keep_by_words(&m, &xs, &plan, lx, el)?;
            self.release_plan(&plan)?;
            return Ok(out);
        }
        // 1. how many are kept
        let count_root = Node::Sel(Box::new(m.clone()), Box::new(Node::ConstI(1)), Box::new(Node::ConstI(0)));
        let unit = i64t.const_zero().into();
        let count = self.inline_loop(&count_root, &plan, lx, Mode::Reduce(Red::Prim(Prim::Sum), false), unit)?.ok_or("internal compiler error: keep count")?;
        let V::I(count) = count else { return Err("internal compiler error: keep count".into()) };
        // 2. those, in order
        let out = self.alloc_vec(dtype_of(el), count)?;
        let data = self.data_of(out)?;
        let f = self.cur_fn.unwrap();
        let pre = self.b.get_insert_block().unwrap();
        let body = self.ctx.append_basic_block(f, "keep_body");
        let put = self.ctx.append_basic_block(f, "keep_put");
        let next = self.ctx.append_basic_block(f, "keep_next");
        let done = self.ctx.append_basic_block(f, "keep_done");
        let none = self.b.build_int_compare(IntPredicate::SLE, lx, i64t.const_zero(), "").s()?;
        self.b.build_conditional_branch(none, done, body).s()?;
        self.b.position_at_end(body);
        let iphi = self.b.build_phi(i64t, "ki").s()?;
        let kphi = self.b.build_phi(i64t, "kk").s()?;
        let (i, kk) = (iphi.as_basic_value().into_int_value(), kphi.as_basic_value().into_int_value());
        let slots = plan.slots.clone();
        let c = self.eval_node(&m, i, &slots)?;
        let c = self.truth(c)?;
        if cannot_fail(&xs) {
            // (an element that cannot stop the program: written whether
            // kept or not, the place moving on only when kept; no branch to
            // guess wrong half the time on a mask of random data. Past the
            // last kept one, the writes go to a slot of their own.)
            let v = self.eval_node(&xs, i, &slots)?;
            let spare = self.entry_alloca_ty(i64t.into(), "keep_spare")?;
            let inside = self.b.build_int_compare(IntPredicate::ULT, kk, count, "").s()?;
            let at = self.b.build_select(inside, data.into_pointer_value(), spare, "").s()?;
            let ix = self.b.build_select(inside, kk, i64t.const_zero(), "").s()?.into_int_value();
            self.store_elem(at, el, ix, v)?;
            let step = self.b.build_int_z_extend(c, i64t, "").s()?;
            let kn = self.b.build_int_add(kk, step, "").s()?;
            let i1 = self.b.build_int_add(i, i64t.const_int(1, false), "").s()?;
            let more = self.b.build_int_compare(IntPredicate::SLT, i1, lx, "").s()?;
            let latch = self.b.get_insert_block().unwrap();
            self.b.build_conditional_branch(more, body, done).s()?;
            iphi.add_incoming(&[(&i64t.const_zero(), pre), (&i1, latch)]);
            kphi.add_incoming(&[(&i64t.const_zero(), pre), (&kn, latch)]);
            // (the blocks of the branchy loop are left unused)
            for bb in [put, next] {
                self.b.position_at_end(bb);
                self.b.build_unreachable().s()?;
            }
            self.b.position_at_end(done);
            self.release_plan(&plan)?;
            return Ok(out);
        }
        let test_end = self.b.get_insert_block().unwrap(); // (the mask may add blocks)
        self.b.build_conditional_branch(c, put, next).s()?;
        self.b.position_at_end(put);
        let v = self.eval_node(&xs, i, &slots)?;
        self.store_elem(data, el, kk, v)?;
        let k1 = self.b.build_int_add(kk, i64t.const_int(1, false), "").s()?;
        let put_end = self.b.get_insert_block().unwrap();
        self.b.build_unconditional_branch(next).s()?;
        self.b.position_at_end(next);
        let kn = self.b.build_phi(i64t, "kn").s()?;
        let body_end = self.b.get_insert_block().unwrap();
        kn.add_incoming(&[(&kk, test_end), (&k1, put_end)]);
        let _ = body_end;
        let i1 = self.b.build_int_add(i, i64t.const_int(1, false), "").s()?;
        let more = self.b.build_int_compare(IntPredicate::SLT, i1, lx, "").s()?;
        let latch = self.b.get_insert_block().unwrap();
        self.b.build_conditional_branch(more, body, done).s()?;
        iphi.add_incoming(&[(&i64t.const_zero(), pre), (&i1, latch)]);
        kphi.add_incoming(&[(&i64t.const_zero(), pre), (&kn.as_basic_value(), latch)]);
        self.b.position_at_end(done);
        self.release_plan(&plan)?;
        Ok(out)
    }

    /// A fused `xs ⌿ mask` from its mask written out first, then 64
    /// elements at a time. The mask goes into a buffer of its own, a byte
    /// (0 or 1) for each element, by one loop over the whole list (SIMD, as
    /// the count was: the lists it reads are made before it or passed in).
    /// Each 64 bytes are then packed into the bits of a word, eight bytes
    /// at a time by a multiply (bit j of the top byte of `x ×
    /// 0x0102040810204080` is byte j of `x`), written over the bytes already
    /// read, and the kept counted by their bits. The result made, a word
    /// of none is skipped and each bit set, lowest first, found by
    /// counting trailing zeros, its element computed and written: one
    /// branch guessed wrong for 64 elements, where filled one at a time
    /// every element cost about ten instructions whether kept or not
    /// (`rle`'s starts of runs, one kept in eight, `wordfreq`'s, `select`'s
    /// partitions). An element is still computed only where it is kept,
    /// and the first failing mask still stops the program first. The
    /// buffer is on the stack for up to 256 elements.
    fn keep_by_words(&mut self, m: &Node, xs: &Node, plan: &Plan<'ctx>, lx: IntValue<'ctx>, el: El) -> R<V<'ctx>> {
        const STACK: u64 = 256;
        let i64t = self.ctx.i64_type();
        let i8t = self.ctx.i8_type();
        let f = self.cur_fn.unwrap();
        let zero = i64t.const_zero();
        let one = i64t.const_int(1, false);
        let c64 = i64t.const_int(64, false);
        // the buffer: whole blocks of 64 bytes, the last one zeroed first
        // (the mask writes the bytes below lx)
        let len = self.b.build_select(self.b.build_int_compare(IntPredicate::SGT, lx, zero, "").s()?, lx, zero, "").s()?.into_int_value();
        let nblk = self.b.build_right_shift(self.b.build_int_add(len, i64t.const_int(63, false), "").s()?, i64t.const_int(6, false), false, "kblocks").s()?;
        let nb = self.b.build_left_shift(self.b.build_select(self.b.build_int_compare(IntPredicate::SGT, nblk, zero, "").s()?, nblk, one, "").s()?.into_int_value(), i64t.const_int(6, false), "").s()?;
        let stack = self.entry_alloca_ty(i64t.array_type((STACK / 8) as u32).into(), "keep_mask")?;
        let small = self.b.build_int_compare(IntPredicate::ULE, nb, i64t.const_int(STACK, false), "").s()?;
        let pre = self.b.get_insert_block().unwrap();
        let heap_bb = self.ctx.append_basic_block(f, "keep_heap");
        let have = self.ctx.append_basic_block(f, "keep_buf");
        self.b.build_conditional_branch(small, have, heap_bb).s()?;
        self.b.position_at_end(heap_bb);
        let hp = self.call_malloc(nb)?;
        let heap_end = self.b.get_insert_block().unwrap();
        self.b.build_unconditional_branch(have).s()?;
        self.b.position_at_end(have);
        let bphi = self.b.build_phi(self.ptr, "kbuf").s()?;
        bphi.add_incoming(&[(&stack, pre), (&hp, heap_end)]);
        let buf = bphi.as_basic_value().into_pointer_value();
        let tail = unsafe { self.b.build_in_bounds_gep(i8t, buf, &[self.b.build_int_sub(nb, c64, "").s()?], "").s()? };
        self.b.build_memset(tail, 8, i8t.const_zero(), c64).s()?;
        self.inline_loop(m, plan, lx, Mode::Map(El::Bool), buf.into())?;
        // each block's bytes packed into a word (written at word k, over
        // bytes of blocks already read), the kept counted
        let magic = i64t.const_int(0x0102_0408_1020_4080, false);
        let pre = self.b.get_insert_block().unwrap();
        let pbody = self.ctx.append_basic_block(f, "keep_pack");
        let pdone = self.ctx.append_basic_block(f, "keep_packed");
        let none = self.b.build_int_compare(IntPredicate::EQ, nblk, zero, "").s()?;
        self.b.build_conditional_branch(none, pdone, pbody).s()?;
        self.b.position_at_end(pbody);
        let tphi = self.b.build_phi(i64t, "kt").s()?;
        let sphi = self.b.build_phi(i64t, "ks").s()?;
        let t = tphi.as_basic_value().into_int_value();
        let mut w = zero;
        for q in 0..8u64 {
            let at = self.b.build_int_add(self.b.build_left_shift(t, i64t.const_int(3, false), "").s()?, i64t.const_int(q, false), "").s()?;
            let xp = unsafe { self.b.build_in_bounds_gep(i64t, buf, &[at], "").s()? };
            let x = self.b.build_load(i64t, xp, "").s()?.into_int_value();
            let bits = self.b.build_right_shift(self.b.build_int_mul(x, magic, "").s()?, i64t.const_int(56, false), false, "").s()?;
            w = self.b.build_or(w, self.b.build_left_shift(bits, i64t.const_int(8 * q, false), "").s()?, "").s()?;
        }
        let wp = unsafe { self.b.build_in_bounds_gep(i64t, buf, &[t], "").s()? };
        self.b.build_store(wp, w).s()?;
        let ctpop = inkwell::intrinsics::Intrinsic::find("llvm.ctpop").and_then(|x| x.get_declaration(&self.module, &[i64t.into()])).ok_or("cannot declare llvm.ctpop")?;
        let pc = self.b.build_call(ctpop, &[w.into()], "").s()?.try_as_basic_value().basic().ok_or("internal compiler error: ctpop")?.into_int_value();
        let s1 = self.b.build_int_add(sphi.as_basic_value().into_int_value(), pc, "").s()?;
        let t1 = self.b.build_int_nuw_add(t, one, "").s()?;
        let more = self.b.build_int_compare(IntPredicate::ULT, t1, nblk, "").s()?;
        self.b.build_conditional_branch(more, pbody, pdone).s()?;
        tphi.add_incoming(&[(&zero, pre), (&t1, pbody)]);
        sphi.add_incoming(&[(&zero, pre), (&s1, pbody)]);
        self.b.position_at_end(pdone);
        let count = self.b.build_phi(i64t, "kcount").s()?;
        count.add_incoming(&[(&zero, pre), (&s1, pbody)]);
        let count = count.as_basic_value().into_int_value();
        // the result, filled
        let out = self.alloc_vec(dtype_of(el), count)?;
        let data = self.data_of(out)?;
        let slots = plan.slots.clone();
        let pre = self.b.get_insert_block().unwrap();
        let wbody = self.ctx.append_basic_block(f, "keep_word");
        let bits_bb = self.ctx.append_basic_block(f, "keep_bit");
        let wnext = self.ctx.append_basic_block(f, "keep_word_next");
        let done = self.ctx.append_basic_block(f, "keep_done");
        self.b.build_conditional_branch(none, done, wbody).s()?;
        self.b.position_at_end(wbody);
        let tphi = self.b.build_phi(i64t, "kt").s()?;
        let kphi = self.b.build_phi(i64t, "kk").s()?;
        let (t, kk) = (tphi.as_basic_value().into_int_value(), kphi.as_basic_value().into_int_value());
        let wp = unsafe { self.b.build_in_bounds_gep(i64t, buf, &[t], "").s()? };
        let word = self.b.build_load(i64t, wp, "kword").s()?.into_int_value();
        let b0 = self.b.build_left_shift(t, i64t.const_int(6, false), "").s()?;
        let any = self.b.build_int_compare(IntPredicate::NE, word, zero, "").s()?;
        self.b.build_conditional_branch(any, bits_bb, wnext).s()?;
        self.b.position_at_end(bits_bb);
        let rphi = self.b.build_phi(i64t, "kr").s()?;
        let qphi = self.b.build_phi(i64t, "kq").s()?;
        let (r, q) = (rphi.as_basic_value().into_int_value(), qphi.as_basic_value().into_int_value());
        let cttz = inkwell::intrinsics::Intrinsic::find("llvm.cttz").and_then(|x| x.get_declaration(&self.module, &[i64t.into()])).ok_or("cannot declare llvm.cttz")?;
        let tz = self.b.build_call(cttz, &[r.into(), self.ctx.bool_type().const_int(1, false).into()], "").s()?.try_as_basic_value().basic().ok_or("internal compiler error: cttz")?.into_int_value();
        let i = self.b.build_int_nuw_add(b0, tz, "").s()?;
        let v = self.eval_node(xs, i, &slots)?;
        self.store_elem(data, el, q, v)?;
        let q1 = self.b.build_int_nsw_add(q, one, "").s()?;
        let r1 = self.b.build_and(r, self.b.build_int_sub(r, one, "").s()?, "").s()?;
        let again = self.b.build_int_compare(IntPredicate::NE, r1, zero, "").s()?;
        let blatch = self.b.get_insert_block().unwrap();
        self.b.build_conditional_branch(again, bits_bb, wnext).s()?;
        rphi.add_incoming(&[(&word, wbody), (&r1, blatch)]);
        qphi.add_incoming(&[(&kk, wbody), (&q1, blatch)]);
        self.b.position_at_end(wnext);
        let kn = self.b.build_phi(i64t, "kkn").s()?;
        kn.add_incoming(&[(&kk, wbody), (&q1, blatch)]);
        let t1 = self.b.build_int_nuw_add(t, one, "").s()?;
        let more = self.b.build_int_compare(IntPredicate::ULT, t1, nblk, "").s()?;
        self.b.build_conditional_branch(more, wbody, done).s()?;
        tphi.add_incoming(&[(&zero, pre), (&t1, wnext)]);
        kphi.add_incoming(&[(&zero, pre), (&kn.as_basic_value(), wnext)]);
        self.b.position_at_end(done);
        let heap_free = self.ctx.append_basic_block(f, "keep_free");
        let after = self.ctx.append_basic_block(f, "keep_after");
        self.b.build_conditional_branch(small, after, heap_free).s()?;
        self.b.position_at_end(heap_free);
        self.call_free(buf)?;
        self.b.build_unconditional_branch(after).s()?;
        self.b.position_at_end(after);
        Ok(out)
    }

    /// `xs ⌿ counts` with counts (integers) on the right, numbers on the
    /// left, a side an expression to fuse: each element written `counts[i]`
    /// times straight into the result, from one evaluation of each side's
    /// parts (`(half ¨ (j => e[2 * j + 1])) ⌿ (half ¨ (j => e[2 * j]))`,
    /// a run-length decoding: no list of the values nor of the counts
    /// built). The counts are read twice: summed (and checked not
    /// negative) first, then the result filled.
    fn fused_replicate(&mut self, e: &Expr) -> R<V<'ctx>> {
        self.fused_at.set(Some(e.span));
        self.note(e.span, "fused", "replicating is fused into one loop writing the result in place, with no arrays in between".into());
        let ExprKind::Prim { args, .. } = &e.kind else { return Err("internal compiler error: not a keep".into()) };
        let el = num_el(self.ty_of(e)).ok_or("internal compiler error: keep of non-numbers")?;
        let i64t = self.ctx.i64_type();
        let mut plan = Plan::default();
        let xs = self.operand(&args[0], &mut plan)?;
        let lx = self.common_len(&plan.lens)?;
        let k = plan.lens.len();
        let m = self.operand(&args[1], &mut plan)?;
        let lm = self.common_len(&plan.lens[k..])?;
        let ne = self.b.build_int_compare(IntPredicate::NE, lx, lm, "").s()?;
        self.panic_if(ne, "⌿ (keep): length mismatch")?;
        let slots = plan.slots.clone();
        let f = self.cur_fn.unwrap();
        let zero = i64t.const_zero();
        let one = i64t.const_int(1, false);
        // 1. the total, and whether a count is negative (their bits or-ed)
        let pre = self.b.get_insert_block().unwrap();
        let cbody = self.ctx.append_basic_block(f, "rep_count");
        let cdone = self.ctx.append_basic_block(f, "rep_counted");
        let none = self.b.build_int_compare(IntPredicate::SLE, lx, zero, "").s()?;
        self.b.build_conditional_branch(none, cdone, cbody).s()?;
        self.b.position_at_end(cbody);
        let iphi = self.b.build_phi(i64t, "ri").s()?;
        let sphi = self.b.build_phi(i64t, "rsum").s()?;
        let ophi = self.b.build_phi(i64t, "rbits").s()?;
        let i = iphi.as_basic_value().into_int_value();
        let c = self.eval_node(&m, i, &slots)?;
        let c = self.to_i64(c)?;
        let s1 = self.b.build_int_add(sphi.as_basic_value().into_int_value(), c, "").s()?;
        let o1 = self.b.build_or(ophi.as_basic_value().into_int_value(), c, "").s()?;
        let i1 = self.b.build_int_add(i, one, "").s()?;
        let more = self.b.build_int_compare(IntPredicate::SLT, i1, lx, "").s()?;
        let latch = self.b.get_insert_block().unwrap();
        self.b.build_conditional_branch(more, cbody, cdone).s()?;
        iphi.add_incoming(&[(&zero, pre), (&i1, latch)]);
        sphi.add_incoming(&[(&zero, pre), (&s1, latch)]);
        ophi.add_incoming(&[(&zero, pre), (&o1, latch)]);
        self.b.position_at_end(cdone);
        let total = self.b.build_phi(i64t, "rtotal").s()?;
        total.add_incoming(&[(&zero, pre), (&s1, latch)]);
        let bits = self.b.build_phi(i64t, "rneg").s()?;
        bits.add_incoming(&[(&zero, pre), (&o1, latch)]);
        let total = total.as_basic_value().into_int_value();
        let neg = self.b.build_int_compare(IntPredicate::SLT, bits.as_basic_value().into_int_value(), zero, "").s()?;
        self.panic_if(neg, "⌿ (keep): negative count")?;
        // 2. each element its count of times, in order, four at a time:
        // the last four may run past the run's end (the next run writes over
        // them) and past the list's (room for three more, its header's
        // room saying so, so the block is given back by that size)
        let room = self.b.build_int_add(total, i64t.const_int(3, false), "").s()?;
        let out = self.alloc_vec(dtype_of(el), room)?;
        {
            let hdr = self.val_ty();
            let p = self.basic(out).into_pointer_value();
            let st = self.b.build_store(self.b.build_struct_gep(hdr, p, 3, "").s()?, total).s()?;
            self.tbaa(st, "header")?;
            let bytes = self.b.build_int_mul(room, i64t.const_int(8, false), "").s()?;
            let desc = self.b.build_int_to_ptr(bytes, self.ptr, "").s()?;
            let st = self.b.build_store(self.b.build_struct_gep(hdr, p, 4, "").s()?, desc).s()?;
            self.tbaa(st, "header")?;
        }
        let data = self.data_of(out)?;
        let pre = self.b.get_insert_block().unwrap();
        let body = self.ctx.append_basic_block(f, "rep_body");
        let put = self.ctx.append_basic_block(f, "rep_put");
        let fill = self.ctx.append_basic_block(f, "rep_fill");
        let next = self.ctx.append_basic_block(f, "rep_next");
        let done = self.ctx.append_basic_block(f, "rep_done");
        self.b.build_conditional_branch(none, done, body).s()?;
        self.b.position_at_end(body);
        let iphi = self.b.build_phi(i64t, "rfi").s()?;
        let kphi = self.b.build_phi(i64t, "rfk").s()?;
        let (i, kk) = (iphi.as_basic_value().into_int_value(), kphi.as_basic_value().into_int_value());
        let c = self.eval_node(&m, i, &slots)?;
        let c = self.to_i64(c)?;
        let some = self.b.build_int_compare(IntPredicate::SGT, c, zero, "").s()?;
        let test_end = self.b.get_insert_block().unwrap();
        self.b.build_conditional_branch(some, put, next).s()?;
        // (the element read only where it is kept, as the filter does: one
        // that may stop the program is not read for a count of 0)
        self.b.position_at_end(put);
        let v = self.eval_node(&xs, i, &slots)?;
        let end = self.b.build_int_add(kk, c, "").s()?;
        let put_end = self.b.get_insert_block().unwrap();
        self.b.build_unconditional_branch(fill).s()?;
        self.b.position_at_end(fill);
        let jphi = self.b.build_phi(i64t, "rj").s()?;
        let j = jphi.as_basic_value().into_int_value();
        for d in 0..4u64 {
            let at = if d == 0 { j } else { self.b.build_int_add(j, i64t.const_int(d, false), "").s()? };
            self.store_elem(data, el, at, v)?;
        }
        let j1 = self.b.build_int_add(j, i64t.const_int(4, false), "").s()?;
        let again = self.b.build_int_compare(IntPredicate::SLT, j1, end, "").s()?;
        let fill_end = self.b.get_insert_block().unwrap();
        self.b.build_conditional_branch(again, fill, next).s()?;
        jphi.add_incoming(&[(&kk, put_end), (&j1, fill_end)]);
        self.b.position_at_end(next);
        let kn = self.b.build_phi(i64t, "rkn").s()?;
        kn.add_incoming(&[(&kk, test_end), (&end, fill_end)]);
        let i1 = self.b.build_int_add(i, one, "").s()?;
        let more = self.b.build_int_compare(IntPredicate::SLT, i1, lx, "").s()?;
        self.b.build_conditional_branch(more, body, done).s()?;
        iphi.add_incoming(&[(&zero, pre), (&i1, next)]);
        kphi.add_incoming(&[(&zero, pre), (&kn.as_basic_value(), next)]);
        self.b.position_at_end(done);
        self.release_plan(&plan)?;
        Ok(out)
    }

    /// `(xs ⌿ mask)[k]`, numbers on the left and truth values on the right,
    /// neither side calling a function: one scan of the mask that stops at
    /// the k-th truth value, where the filter counted all of them, built the
    /// list, and the index read one element of it.
    pub(crate) fn keep_nth_fusible(&self, base: &Expr) -> bool {
        let ExprKind::Prim { prim: Prim::Keep, args } = &base.kind else { return false };
        args.len() == 2
            && matches!(num_el(self.ty_of(&args[0])), Some(El::I64 | El::F64))
            && num_el(self.ty_of(&args[1])) == Some(El::Bool)
            && num_el(self.ty_of(base)).is_some()
            && !args.iter().any(calls)
    }

    pub(crate) fn fused_keep_nth(&mut self, base: &Expr, index: &Expr) -> R<V<'ctx>> {
        self.fused_at.set(Some(base.span));
        self.note(base.span, "fused", "the filter stops at the element read: one scan, the filtered list never built".into());
        let ExprKind::Prim { args, .. } = &base.kind else { return Err("internal compiler error: not a keep".into()) };
        let i64t = self.ctx.i64_type();
        let mut plan = Plan::default();
        let xs = self.operand(&args[0], &mut plan)?;
        let lx = self.common_len(&plan.lens)?;
        let k = plan.lens.len();
        let m = self.operand(&args[1], &mut plan)?;
        let lm = self.common_len(&plan.lens[k..])?;
        let ne = self.b.build_int_compare(IntPredicate::NE, lx, lm, "").s()?;
        self.panic_if(ne, "⌿ (keep): length mismatch")?;
        let want = self.expr(index)?;
        let want = self.to_i64(want)?;
        let f = self.cur_fn.unwrap();
        let pre = self.b.get_insert_block().unwrap();
        let body = self.ctx.append_basic_block(f, "nth_body");
        let hit = self.ctx.append_basic_block(f, "nth_hit");
        let count = self.ctx.append_basic_block(f, "nth_count");
        let next = self.ctx.append_basic_block(f, "nth_next");
        let fail = self.ctx.append_basic_block(f, "nth_fail");
        let found = self.ctx.append_basic_block(f, "nth_found");
        let none = self.b.build_int_compare(IntPredicate::SLE, lx, i64t.const_zero(), "").s()?;
        self.b.build_conditional_branch(none, fail, body).s()?;
        self.b.position_at_end(body);
        let iphi = self.b.build_phi(i64t, "ni").s()?;
        let kphi = self.b.build_phi(i64t, "nk").s()?;
        let (i, kk) = (iphi.as_basic_value().into_int_value(), kphi.as_basic_value().into_int_value());
        let slots = plan.slots.clone();
        let c = self.eval_node(&m, i, &slots)?;
        let c = self.truth(c)?;
        let test_end = self.b.get_insert_block().unwrap();
        self.b.build_conditional_branch(c, hit, next).s()?;
        self.b.position_at_end(hit);
        let at = self.b.build_int_compare(IntPredicate::EQ, kk, want, "").s()?;
        self.b.build_conditional_branch(at, found, count).s()?;
        self.b.position_at_end(count);
        let k1 = self.b.build_int_add(kk, i64t.const_int(1, false), "").s()?;
        self.b.build_unconditional_branch(next).s()?;
        self.b.position_at_end(next);
        let kn = self.b.build_phi(i64t, "nkn").s()?;
        kn.add_incoming(&[(&kk, test_end), (&k1, count)]);
        let kn = kn.as_basic_value().into_int_value();
        let i1 = self.b.build_int_add(i, i64t.const_int(1, false), "").s()?;
        let more = self.b.build_int_compare(IntPredicate::SLT, i1, lx, "").s()?;
        self.b.build_conditional_branch(more, body, fail).s()?;
        iphi.add_incoming(&[(&i64t.const_zero(), pre), (&i1, next)]);
        kphi.add_incoming(&[(&i64t.const_zero(), pre), (&kn, next)]);
        // past the end: as indexing the filtered list (of `kept` elements)
        self.b.position_at_end(fail);
        let kept = self.b.build_phi(i64t, "nkept").s()?;
        kept.add_incoming(&[(&i64t.const_zero(), pre), (&kn, next)]);
        self.call_rt("mim_bounds_fail", &[want.into(), kept.as_basic_value().into()])?;
        self.b.build_unreachable().s()?;
        self.b.position_at_end(found);
        let v = self.eval_node(&xs, i, &slots)?;
        self.release_plan(&plan)?;
        Ok(v)
    }

    /// `+/ ×/ ≢` over `xs ⌿ mask` (a list of truth values): one pass, the
    /// filtered list never built.
    pub(crate) fn keep_fusible(&self, prim: Prim, arg: &Expr) -> bool {
        let ExprKind::Prim { prim: Prim::Keep, args } = &arg.kind else { return false };
        matches!(prim, Prim::Sum | Prim::Product | Prim::Len)
            && args.len() == 2
            && matches!(num_el(self.ty_of(&args[0])), Some(El::I64 | El::F64))
            && num_el(self.ty_of(&args[1])) == Some(El::Bool)
    }

    pub(crate) fn fused_reduce_keep(&mut self, prim: Prim, arg: &Expr) -> R<V<'ctx>> {
        self.fused_at.set(Some(arg.span));
        self.note(arg.span, "fused", "the filter and the reduction are one loop, with no arrays in between; it is split over the cores when large, and uses SIMD where the CPU has it".into());
        let ExprKind::Prim { args, .. } = &arg.kind else { return Err("internal compiler error: not a keep".into()) };
        let mut plan = Plan::default();
        let xs = self.operand(&args[0], &mut plan)?;
        let lx = self.common_len(&plan.lens)?;
        let k = plan.lens.len();
        let m = self.operand(&args[1], &mut plan)?;
        let lm = self.common_len(&plan.lens[k..])?;
        let ne = self.b.build_int_compare(IntPredicate::NE, lx, lm, "").s()?;
        self.panic_if(ne, "⌿ (keep): length mismatch")?;
        plan.lens = vec![lx];
        let float = num_el(self.ty_of(&args[0])) == Some(El::F64);
        let (root, prim, float) = match prim {
            // the count: how many truth values hold
            Prim::Len => (Node::Sel(Box::new(m), Box::new(Node::ConstI(1)), Box::new(Node::ConstI(0))), Prim::Sum, false),
            _ => {
                let unit = match (prim, float) {
                    (Prim::Product, true) => Node::ConstF(1.0),
                    (Prim::Product, false) => Node::ConstI(1),
                    (_, true) => Node::ConstF(0.0),
                    _ => Node::ConstI(0),
                };
                (Node::Sel(Box::new(m), Box::new(xs), Box::new(unit)), prim, float)
            }
        };
        self.fused_reduce_root(prim, root, plan, float)
    }

    /// A reduction (`+/ ×/ ⌈/ ⌊/ ≢`) over a fusible expression: no array is built.
    pub(crate) fn fused_reduce(&mut self, prim: Prim, arg: &Expr) -> R<V<'ctx>> {
        self.fused_at.set(Some(arg.span));
        self.note(arg.span, "fused", "the operations and the reduction are one loop, with no arrays in between; it is split over the cores when large, and uses SIMD where the CPU has it".into());
        let mut plan = Plan::default();
        let root = self.build(arg, &mut plan)?;
        let float = num_el(self.ty_of(arg)) == Some(El::F64);
        self.fused_reduce_root(prim, root, plan, float)
    }

    /// `all(e)` and `any(e)` (the prelude's: `+/ mask` against `≢ mask` or
    /// 0) over truth values computed element by element: counted in one
    /// loop, no list of them made (a sudoku's `all(sort(row) == ⍳ 9 + 1)`)
    pub(crate) fn fused_all_any(&mut self, all: bool, arg: &Expr) -> R<V<'ctx>> {
        self.fused_at.set(Some(arg.span));
        self.note(arg.span, "fused", "the operations and the reduction are one loop, with no arrays in between; it is split over the cores when large, and uses SIMD where the CPU has it".into());
        let mut plan = Plan::default();
        let root = self.build(arg, &mut plan)?;
        let n = self.plan_len(&plan)?;
        let s = self.fused_reduce_root(Prim::Sum, root, plan, false)?;
        let s = self.to_i64(s)?;
        let r = if all {
            self.b.build_int_compare(IntPredicate::EQ, s, n, "all").s()?
        } else {
            self.b.build_int_compare(IntPredicate::SGT, s, self.ctx.i64_type().const_zero(), "any").s()?
        };
        Ok(V::B(r))
    }

    /// The IR's reduction: `+/ ×/ ⌈/ ⌊/` of the elements `t` computes, in
    /// one loop (SIMD, split over the cores when large). Of a list alone,
    /// `⌈/` and `⌊/` of an empty one stop the program, as the runtime's
    /// reductions do; of a computation they give the identity, as fused
    /// reductions always have.
    pub(crate) fn reduce_tree(&mut self, prim: Prim, t: &mimic_ir::Tree, val: &dyn Fn(mimic_ir::Val) -> R<V<'ctx>>, el: El, span: mimic_syntax::Span) -> R<V<'ctx>> {
        let mut plan = Plan::default();
        let root = self.ir_node(t, val, &mut plan)?;
        if !matches!(t, mimic_ir::Tree::Leaf(..)) {
            self.fused_at.set(Some(span));
            self.note(span, "fused", "the operations and the reduction are one loop, with no arrays in between; it is split over the cores when large, and uses SIMD where the CPU has it".into());
        }
        if matches!(t, mimic_ir::Tree::Leaf(..)) && matches!(prim, Prim::Maximum | Prim::Minimum) {
            let n = self.plan_len(&plan)?;
            let empty = self.b.build_int_compare(IntPredicate::EQ, n, self.ctx.i64_type().const_zero(), "empty").s()?;
            self.panic_if(empty, "maximum/minimum of an empty array")?;
        }
        self.fused_reduce_root(prim, root, plan, el == El::F64)
    }

    fn fused_reduce_root(&mut self, prim: Prim, root: Node, plan: Plan<'ctx>, float: bool) -> R<V<'ctx>> {
        let n = self.plan_len(&plan)?;
        if prim == Prim::Len {
            self.release_plan(&plan)?;
            return Ok(V::I(n));
        }
        // `count(b, c => …)` over bytes, the function unable to fail: its
        // answer for each of the 256 bytes in a table, and the runtime
        // counts with it (a byte or a range of bytes: 16 compared at once)
        if prim == Prim::Sum
            && !float
            && let Node::Apply { arg, rt: Ty::Bool, total: true, depth: false, heavy: false, .. } = &root
            && let Node::Leaf(s, El::U8) = **arg
        {
            let i64t = self.ctx.i64_type();
            let f = self.cur_fn.unwrap();
            let (table_bb, loop_bb, done_bb) = (self.ctx.append_basic_block(f, "count_table"), self.ctx.append_basic_block(f, "count_loop"), self.ctx.append_basic_block(f, "count_done"));
            let big = self.b.build_int_compare(IntPredicate::SGE, n, i64t.const_int(4096, false), "").s()?;
            self.b.build_conditional_branch(big, table_bb, loop_bb).s()?;
            self.b.position_at_end(table_bb);
            let tab = self.entry_alloca_ty(self.ctx.i8_type().array_type(256).into(), "bytes_table")?;
            let mut each = root.clone();
            if let Node::Apply { arg, .. } = &mut each {
                **arg = Node::Index;
            }
            self.inline_loop(&each, &plan, i64t.const_int(256, false), Mode::Map(El::Bool), tab.into())?;
            let data = plan.slots[s];
            let c = self.call_rt("mim_count_u8_table", &[data.into(), n.into(), tab.into()])?.ok_or("internal compiler error: count")?.into_int_value();
            self.release_plan(&plan)?;
            let table_end = self.b.get_insert_block().unwrap();
            self.b.build_unconditional_branch(done_bb).s()?;
            self.b.position_at_end(loop_bb);
            let r = self.fused_reduce_loop(Red::Prim(prim), root, plan, float)?;
            let r = self.to_i64(r)?;
            let loop_end = self.b.get_insert_block().unwrap();
            self.b.build_unconditional_branch(done_bb).s()?;
            self.b.position_at_end(done_bb);
            let phi = self.b.build_phi(i64t, "count").s()?;
            phi.add_incoming(&[(&c, table_end), (&r, loop_end)]);
            return Ok(V::I(phi.as_basic_value().into_int_value()));
        }
        // `⌈/` and `⌊/` of u64s: the order of their bits with the top one
        // flipped is the signed order the loop compares in
        if matches!(prim, Prim::Maximum | Prim::Minimum) && !float && matches!(root, Node::Leaf(_, El::Int(types::Ik::U64)) | Node::Narrow(El::Int(types::Ik::U64), _)) {
            let top = Node::ConstI(i64::MIN);
            let r = self.fused_reduce_loop(Red::Prim(prim), Node::Bin(BinOp::BitXor, Box::new(root), Box::new(top)), plan, float)?;
            let r = self.to_i64(r)?;
            let r = self.b.build_xor(r, self.ctx.i64_type().const_int(1 << 63, false), "").s()?;
            return Ok(V::N(r, types::Ik::U64));
        }
        self.fused_reduce_loop(Red::Prim(prim), root, plan, float)
    }

    /// `xs ▷ gather(f)` over a fusible expression of integers, `f` an
    /// operator (`(a, b) => a | b`, `gather(^)`, `+ × ⌈ ⌊ & | ^`): one loop
    /// combining the elements as they are computed, no list made (an
    /// automaton's step, `⍳ ≢ n.kind ¨ (s => …) ▷ gather((a, b) => a | b)`,
    /// made and freed a list for every character). The operators are
    /// associative on integers, so the result is the same in any grouping;
    /// an empty list stops the program, as the runtime's `gather` does.
    pub(crate) fn fused_gather(&mut self, op: BinOp, arg: &Expr) -> R<V<'ctx>> {
        self.fused_at.set(Some(arg.span));
        self.note(arg.span, "fused", "the operations and the reduction are one loop, with no arrays in between; it is split over the cores when large, and uses SIMD where the CPU has it".into());
        let mut plan = Plan::default();
        let root = self.build(arg, &mut plan)?;
        let n = self.plan_len(&plan)?;
        let z = self.b.build_int_compare(IntPredicate::EQ, n, self.ctx.i64_type().const_zero(), "").s()?;
        self.panic_if(z, "gather of an empty array: there is no first value to start from")?;
        let red = match op {
            BinOp::Add => Red::Prim(Prim::Sum),
            BinOp::Mul => Red::Prim(Prim::Product),
            BinOp::Max => Red::Prim(Prim::Maximum),
            BinOp::Min => Red::Prim(Prim::Minimum),
            op => Red::Bits(op),
        };
        self.fused_reduce_loop(red, root, plan, false)
    }

    fn fused_reduce_loop(&mut self, red: Red, root: Node, plan: Plan<'ctx>, float: bool) -> R<V<'ctx>> {
        let n = self.plan_len(&plan)?;
        let i64t = self.ctx.i64_type();
        let acc_ty: BasicTypeEnum = if float { self.ctx.f64_type().into() } else { i64t.into() };
        if matches!(red, Red::Prim(Prim::Maximum | Prim::Minimum)) {
            let z = self.b.build_int_compare(IntPredicate::EQ, n, i64t.const_zero(), "").s()?;
            self.panic_if(z, "maximum/minimum of an empty array")?;
        }
        let mode = Mode::Reduce(red, float);
        // elements that may each be much work: computed timed (and shared
        // out) into a buffer, then combined here in order
        if heavy(&root) {
            let el = if float { El::F64 } else { El::I64 };
            let k = self.emit_kernel(&root, &plan, Mode::Map(el))?;
            let tmp = self.alloc_vec(dtype_of(el), n)?;
            let data = self.data_of(tmp)?;
            // (the GPU computes the elements when it can; they are combined
            // here, in order, either way)
            self.gpu_or(&root, &plan, el, n, data, |cg| {
                let ctx = cg.pack_ctx(&plan, &[data, cg.ctx.i64_type().const_zero().into()])?;
                cg.timed_apply(n, k, ctx)
            })?;
            self.release_plan(&plan)?;
            let mut p2 = Plan::default();
            p2.lens.push(n);
            p2.slots.push(data);
            let leaf = Node::Leaf(0, el);
            let r = self.inline_loop(&leaf, &p2, n, mode, i64t.const_zero().into())?;
            self.drop_tmp(tmp)?;
            return r.ok_or_else(|| "internal compiler error: reduction".into());
        }
        let unit = self.ctx.i64_type().const_zero().into();
        // a sum in 32-bit blocks no longer than the grain: one chunk on this
        // thread whatever happens, so its loop is written here, in the
        // function the reduction is in (a short dot product per element of
        // a map: no context, no call, no partial results), keeping the
        // kernel's 32-bit vectors (a plain loop of 64-bit sums made such
        // reductions slower). Longer ones: the kernel, below.
        let narrow = match (red, self.narrow_acc(&root, mode)) {
            (Red::Prim(p), Some(kb)) if !n.get_sign_extended_constant().is_some_and(|c| c <= 64) => Some((p, kb)),
            _ => None,
        };
        let (here_end, here_v, far) = if let Some((p, kb)) = narrow {
            let f = self.cur_fn.unwrap();
            let (here, far, join) = (self.ctx.append_basic_block(f, "red_here"), self.ctx.append_basic_block(f, "red_far"), self.ctx.append_basic_block(f, "red_joined"));
            let grain = self.grain()?;
            let one = self.b.build_int_compare(IntPredicate::SLE, n, grain, "").s()?;
            self.b.build_conditional_branch(one, here, far).s()?;
            self.b.position_at_end(here);
            let known_len = plan.lens.iter().find_map(|l| l.get_zero_extended_constant());
            let v = self.narrow_reduce(&root, &plan.slots, p, (i64t.const_zero(), n), kb, known_len)?;
            let here_end = self.b.get_insert_block().unwrap();
            self.b.build_unconditional_branch(join).s()?;
            self.b.position_at_end(far);
            (Some(here_end), Some(v), Some(join))
        } else {
            (None, None, None)
        };
        let r = self.small_or_kernel(&root, &plan, n, mode, unit, |cg| {
            // the parallel way in a function of its own, handed the
            // kernel's context (its last two slots, the partial results and
            // the grain, filled there) and the count: the function the
            // reduction is in stays small, and when the kernel only reads
            // memory the call is known to change none its caller can see,
            // so a loop calling that function (inlined) keeps its reads of
            // lists out of the loop (`regex`'s step, a `⍳ ≢ n.kind ¨ (s =>
            // …) ▷ gather(|)` for every character)
            let k = cg.emit_kernel(&root, &plan, mode)?;
            cg.reduce_outlined = true;
            let slots = plan.slots.len() as u64;
            let ctx = cg.pack_ctx(&plan, &[cg.ptr.const_null().into(), i64t.const_zero().into()])?;
            let name = format!("{}$reduce", k.get_name().to_string_lossy());
            let rf = cg.module.add_function(&name, acc_ty.fn_type(&[cg.ptr.into(), i64t.into()], false), Some(Linkage::Internal));
            let kind = |n: &str| inkwell::attributes::Attribute::get_named_enum_kind_id(n);
            rf.add_attribute(inkwell::attributes::AttributeLoc::Function, cg.ctx.create_enum_attribute(kind("noinline"), 0));
            // (the context is read while the call runs, not kept: the
            // caller's stack slot does not escape, so what the caller reads
            // through other pointers is known not to be it)
            if kind("captures") != 0 {
                rf.add_attribute(inkwell::attributes::AttributeLoc::Param(0), cg.ctx.create_enum_attribute(kind("captures"), 0));
            }
            if cg.reads_only(&root) {
                // memory(read, argmem: readwrite, inaccessiblemem:
                // readwrite): the context it is handed, the thread pool's
                // own state and its partial results (its own) written, any
                // other memory only read (two bits a kind of memory, six
                // kinds: argmem, inaccessiblemem, errnomem, other, two of
                // the target's)
                rf.add_attribute(inkwell::attributes::AttributeLoc::Function, cg.ctx.create_enum_attribute(kind("memory"), 0x55F));
            }
            cg.in_new_fn(rf, |cg| {
                let ctx = rf.get_nth_param(0).unwrap().into_pointer_value();
                let n = rf.get_nth_param(1).unwrap().into_int_value();
                // one partial result per fixed-size chunk, combined in chunk order
                let grain = cg.grain()?;
                let g1 = cg.b.build_int_sub(grain, i64t.const_int(1, false), "").s()?;
                let nc = cg.b.build_int_add(n, g1, "").s()?;
                let nc = cg.b.build_int_signed_div(nc, grain, "").s()?;
                let bytes = cg.b.build_int_mul(nc, i64t.const_int(8, false), "").s()?;
                let bytes = cg.b.build_int_add(bytes, i64t.const_int(8, false), "").s()?;
                let (partials, heap) = cg.partials_buf(nc, bytes)?;
                let at = |cg: &Self, k: u64| unsafe { cg.b.build_in_bounds_gep(i64t, ctx, &[i64t.const_int(k, false)], "") };
                cg.b.build_store(at(cg, slots).s()?, partials).s()?;
                cg.b.build_store(at(cg, slots + 1).s()?, grain).s()?;
                cg.par_for(n, k, ctx)?;
                // combine the partials in order
                let f = cg.cur_fn.unwrap();
                let pre = cg.b.get_insert_block().unwrap();
                let body = cg.ctx.append_basic_block(f, "comb");
                let done = cg.ctx.append_basic_block(f, "comb_done");
                let ident = cg.identity(mode, float);
                let none = cg.b.build_int_compare(IntPredicate::EQ, nc, i64t.const_zero(), "").s()?;
                cg.b.build_conditional_branch(none, done, body).s()?;
                cg.b.position_at_end(body);
                let kphi = cg.b.build_phi(i64t, "k").s()?;
                let aphi = cg.b.build_phi(acc_ty, "a").s()?;
                let kk = kphi.as_basic_value().into_int_value();
                let p = unsafe { cg.b.build_in_bounds_gep(acc_ty, partials, &[kk], "").s()? };
                let part = cg.b.build_load(acc_ty, p, "").s()?;
                let pv = if float { V::F(part.into_float_value()) } else { V::I(part.into_int_value()) };
                let next = cg.combine(red, float, aphi.as_basic_value(), pv)?;
                let k1 = cg.b.build_int_add(kk, i64t.const_int(1, false), "").s()?;
                let more = cg.b.build_int_compare(IntPredicate::SLT, k1, nc, "").s()?;
                let latch = cg.b.get_insert_block().unwrap();
                cg.b.build_conditional_branch(more, body, done).s()?;
                kphi.add_incoming(&[(&i64t.const_zero(), pre), (&k1, latch)]);
                aphi.add_incoming(&[(&ident, pre), (&next, latch)]);
                cg.b.position_at_end(done);
                let res = cg.b.build_phi(acc_ty, "red").s()?;
                res.add_incoming(&[(&ident, pre), (&next, latch)]);
                cg.free_partials(partials, heap)?;
                cg.b.build_return(Some(&res.as_basic_value())).s()?;
                Ok(())
            })?;
            let r = cg.b.build_call(rf, &[ctx.into(), n.into()], "").s()?.try_as_basic_value().basic().ok_or("internal compiler error: reduction without a result")?;
            Ok(Some(if float { V::F(r.into_float_value()) } else { V::I(r.into_int_value()) }))
        })?;
        let r = r.ok_or("internal compiler error: reduction without a result")?;
        let r = match (here_end, here_v, far) {
            (Some(he), Some(hv), Some(join)) => {
                let fe = self.b.get_insert_block().unwrap();
                self.b.build_unconditional_branch(join).s()?;
                self.b.position_at_end(join);
                let phi = self.b.build_phi(i64t, "red").s()?;
                phi.add_incoming(&[(&hv, he), (&self.basic(r), fe)]);
                V::I(phi.as_basic_value().into_int_value())
            }
            _ => r,
        };
        self.release_plan(&plan)?;
        Ok(r)
    }

    /// Whether a kernel computing `root` writes no memory but its own
    /// (stack slots) and its partial results: its functions (a map's
    /// function and its other versions) defined already, each storing only
    /// to its own stack slots and calling only LLVM's intrinsics that do
    /// not write memory, a failed index or panic (which end the program),
    /// or functions of the same kind.
    fn reads_only(&self, root: &Node) -> bool {
        fn names(n: &Node, out: &mut Vec<String>) {
            match n {
                Node::Apply { f, arg, simd, split, narrow, .. } => {
                    out.push(f.clone());
                    out.extend(simd.as_ref().map(|s| s.0.clone()));
                    out.extend(split.as_ref().map(|s| s.0.clone()));
                    out.extend(narrow.clone());
                    names(arg, out);
                }
                Node::Bin(_, a, b) => {
                    names(a, out);
                    names(b, out);
                }
                Node::Un(_, a) | Node::Rev(_, a) | Node::Shift(_, a) | Node::Narrow(_, a) | Node::Trans(_, _, a) | Node::RowRed(_, _, _, a) => names(a, out),
                Node::Sel(c, a, b) => {
                    names(c, out);
                    names(a, out);
                    names(b, out);
                }
                _ => {}
            }
        }
        let mut fs = Vec::new();
        names(root, &mut fs);
        let mut seen = std::collections::HashSet::new();
        fs.iter().all(|f| self.module.get_function(f).is_some_and(|f| fn_reads_only(&self.module, f, &mut seen, 4)))
    }

    /// `xs ▷ trail(+)` (or × max min) over a fusible expression: one kernel
    /// sums each chunk, the sums become each chunk's starting offset, and a
    /// second kernel writes the running results. No input array is built.
    pub(crate) fn fused_trail(&mut self, prim: Prim, arg: &Expr) -> R<V<'ctx>> {
        self.fused_at.set(Some(arg.span));
        self.note(arg.span, "fused", "the running results are one parallel scan, with no arrays in between; it is split over the cores when large, and uses SIMD where the CPU has it".into());
        let el = num_el(self.ty_of(arg)).ok_or("internal compiler error: fused_trail on a non-numeric array")?;
        let float = el == El::F64;
        let i64t = self.ctx.i64_type();
        let acc_ty: BasicTypeEnum = if float { self.ctx.f64_type().into() } else { i64t.into() };
        let mut plan = Plan::default();
        let root = self.build(arg, &mut plan)?;
        let n = self.plan_len(&plan)?;
        let out = self.alloc_vec(dtype_of(el), n)?;
        let data = self.data_of(out)?;
        // chunks 16 times the usual: a scan writes all it reads, and many
        // small chunks first-touched by turns on different threads made the
        // parallel scan slower than one thread on Windows (and no faster
        // elsewhere); fixed, so float results do not depend on the threads
        let grain = self.grain()?;
        let grain = self.b.build_int_mul(grain, i64t.const_int(16, false), "scan_grain").s()?;
        let g1 = self.b.build_int_sub(grain, i64t.const_int(1, false), "").s()?;
        let nc = self.b.build_int_add(n, g1, "").s()?;
        let nc = self.b.build_int_signed_div(nc, grain, "").s()?;
        let bytes = self.b.build_int_mul(nc, i64t.const_int(8, false), "").s()?;
        let bytes = self.b.build_int_add(bytes, i64t.const_int(8, false), "").s()?;
        let (parts, heap) = self.partials_buf(nc, bytes)?;
        let f = self.cur_fn.unwrap();
        // one chunk (one core, or a short list): it starts from nothing, so
        // the first pass (each chunk's total) is skipped
        let ident = self.identity(Mode::Reduce(Red::Prim(prim), float), float);
        let one = self.b.build_int_compare(IntPredicate::SLE, nc, i64t.const_int(1, false), "").s()?;
        let th = self.threads()?;
        let one_thread = self.b.build_int_compare(IntPredicate::SLE, th, i64t.const_int(1, false), "").s()?;
        let one = self.b.build_or(one, one_thread, "").s()?;
        let single = self.ctx.append_basic_block(f, "scan_one");
        let multi = self.ctx.append_basic_block(f, "scan_many");
        let scan = self.ctx.append_basic_block(f, "scan");
        self.b.build_conditional_branch(one, single, multi).s()?;
        self.b.position_at_end(single);
        self.b.build_store(parts, ident).s()?;
        self.b.build_unconditional_branch(scan).s()?;
        self.b.position_at_end(multi);
        // 1: each chunk's own total
        let k1 = self.emit_kernel(&root, &plan, Mode::Reduce(Red::Prim(prim), float))?;
        let ctx1 = self.pack_ctx(&plan, &[parts.into(), grain.into()])?;
        self.par_for_grain(n, grain, k1, ctx1)?;
        // 2: totals → starting offsets (in place, in chunk order)
        let pre = self.b.get_insert_block().unwrap();
        let body = self.ctx.append_basic_block(f, "offs");
        let done = self.ctx.append_basic_block(f, "offs_done");
        let none = self.b.build_int_compare(IntPredicate::EQ, nc, i64t.const_zero(), "").s()?;
        self.b.build_conditional_branch(none, done, body).s()?;
        self.b.position_at_end(body);
        let kphi = self.b.build_phi(i64t, "k").s()?;
        let rphi = self.b.build_phi(acc_ty, "run").s()?;
        let kk = kphi.as_basic_value().into_int_value();
        let p = unsafe { self.b.build_in_bounds_gep(acc_ty, parts, &[kk], "").s()? };
        let total = self.b.build_load(acc_ty, p, "").s()?;
        self.b.build_store(p, rphi.as_basic_value()).s()?;
        let tv = if float { V::F(total.into_float_value()) } else { V::I(total.into_int_value()) };
        let next = self.combine(Red::Prim(prim), float, rphi.as_basic_value(), tv)?;
        let k1n = self.b.build_int_add(kk, i64t.const_int(1, false), "").s()?;
        let more = self.b.build_int_compare(IntPredicate::SLT, k1n, nc, "").s()?;
        let latch = self.b.get_insert_block().unwrap();
        self.b.build_conditional_branch(more, body, done).s()?;
        kphi.add_incoming(&[(&i64t.const_zero(), pre), (&k1n, latch)]);
        rphi.add_incoming(&[(&ident, pre), (&next, latch)]);
        self.b.position_at_end(done);
        self.b.build_unconditional_branch(scan).s()?;
        self.b.position_at_end(scan);
        // 3: the running results (one thread: the whole list is one chunk)
        let k2 = self.emit_kernel(&root, &plan, Mode::Scan(prim, el))?;
        let sgrain = self.b.build_select(one, n, grain, "").s()?.into_int_value();
        let sgrain = self.b.build_select(self.b.build_int_compare(IntPredicate::SGT, sgrain, i64t.const_zero(), "").s()?, sgrain, grain, "").s()?.into_int_value();
        let ctx2 = self.pack_ctx(&plan, &[data, sgrain.into(), parts.into()])?;
        self.scan_for(n, grain, k2, ctx2, one)?;
        self.release_plan(&plan)?;
        self.free_partials(parts, heap)?;
        Ok(out)
    }

    /// The elements of a vector just allocated: a new vector keeps them
    /// right after its header (alloc in mimic_rt.c), so this is an address,
    /// not a load, and LLVM sees they belong to the new vector alone.
    /// The block of record `r` (held once, `nf` fields, its handles given
    /// away) back to this thread's free list, as the inline release does;
    /// past the inline classes or a full list, the runtime's.
    fn free_shell(&self, r: PointerValue<'ctx>, nf: u64) -> R<()> {
        let (i64t, i32t) = (self.ctx.i64_type(), self.ctx.i32_type());
        let f = self.cur_fn.ok_or("internal compiler error: outside a function")?;
        let c = self.size_class_of(&self.b, i64t.const_int(nf * 8, false))?;
        let ht = self.heap_ty();
        let h = self.b.build_call(self.rt("mim_heap"), &[], "heap").s()?.try_as_basic_value().basic().unwrap().into_pointer_value();
        let zero = i32t.const_zero();
        let fits = c.get_zero_extended_constant().is_some_and(|c| c < super::INLINE_CLASSES);
        let (push_bb, slow_bb, done) = (self.ctx.append_basic_block(f, "shell_push"), self.ctx.append_basic_block(f, "shell_slow"), self.ctx.append_basic_block(f, "shell_done"));
        if !fits {
            self.b.build_unconditional_branch(slow_bb).s()?;
        } else {
            let lenp = unsafe { self.b.build_in_bounds_gep(ht, h, &[zero, i32t.const_int(1, false), c], "").s()? };
            let fl = self.b.build_load(i32t, lenp, "").s()?.into_int_value();
            let room = self.b.build_int_compare(IntPredicate::ULT, fl, i32t.const_int(1 << 18, false), "").s()?; // FREE_LIST_CAP
            self.b.build_conditional_branch(room, push_bb, slow_bb).s()?;
            self.b.position_at_end(push_bb);
            let slot = unsafe { self.b.build_in_bounds_gep(ht, h, &[zero, zero, c], "").s()? };
            let head = self.b.build_load(self.ptr, slot, "").s()?;
            self.b.build_store(r, head).s()?;
            self.b.build_store(slot, r).s()?;
            self.b.build_store(lenp, self.b.build_int_add(fl, i32t.const_int(1, false), "").s()?).s()?;
            let livep = self.b.build_struct_gep(ht, h, 2, "").s()?;
            let live = self.b.build_load(self.ptr, livep, "").s()?.into_pointer_value();
            let cnt = self.b.build_load(i64t, live, "").s()?;
            inkwell::values::BasicValue::as_instruction_value(&cnt).unwrap().set_atomic_ordering(inkwell::AtomicOrdering::Monotonic).map_err(|e| e.to_string())?;
            let st = self.b.build_store(live, self.b.build_int_sub(cnt.into_int_value(), i64t.const_int(1, false), "").s()?).s()?;
            st.set_atomic_ordering(inkwell::AtomicOrdering::Monotonic).map_err(|e| e.to_string())?;
            self.b.build_unconditional_branch(done).s()?;
        }
        self.b.position_at_end(slow_bb);
        let sf = self.recs_fn("mim_recs_free_shell", &[self.ptr.into()], None);
        self.b.build_call(sf, &[r.into()], "").s()?;
        self.b.build_unconditional_branch(done).s()?;
        self.b.position_at_end(done);
        Ok(())
    }

    /// `xs ¨ f ¨ g …` over records stored flat, `xs` (held once here) taken
    /// over and each record changed in place: one loop over the cores, each
    /// element a record its function takes over (`comp`: the stages, called
    /// here, so its code joins the loop's), its fields put back where they
    /// were. A record the stages give back held once is the next element's.
    pub(crate) fn recs_chain(&mut self, xs: PointerValue<'ctx>, n: IntValue<'ctx>, nf: u64, desc: PointerValue<'ctx>, comp: FunctionValue<'ctx>) -> R<()> {
        let i64t = self.ctx.i64_type();
        let always = self.ctx.create_enum_attribute(inkwell::attributes::Attribute::get_named_enum_kind_id("alwaysinline"), 0);
        comp.add_attribute(inkwell::attributes::AttributeLoc::Function, always);
        self.lambdas += 1;
        let ft = self.ctx.void_type().fn_type(&[self.ptr.into(), i64t.into(), i64t.into()], false);
        let k = self.module.add_function(&self.kernel_name(), ft, Some(Linkage::Internal));
        self.kernels.push(k.get_name().to_string_lossy().into_owned());
        self.in_new_fn(k, |cg| {
            let entry = cg.b.get_insert_block().ok_or("internal compiler error: no block")?;
            let ctxp = k.get_nth_param(0).unwrap().into_pointer_value();
            let lo = k.get_nth_param(1).unwrap().into_int_value();
            let hi = k.get_nth_param(2).unwrap().into_int_value();
            let data = cg.b.build_load(cg.ptr, ctxp, "data").s()?.into_pointer_value();
            let dp = unsafe { cg.b.build_in_bounds_gep(cg.ptr, ctxp, &[i64t.const_int(1, false)], "").s()? };
            let desc = cg.b.build_load(cg.ptr, dp, "desc").s()?.into_pointer_value();
            let spare = cg.b.build_alloca(cg.ptr, "spare").s()?;
            cg.b.build_store(spare, cg.ptr.const_null()).s()?;
            let (body, done) = (cg.ctx.append_basic_block(k, "body"), cg.ctx.append_basic_block(k, "done"));
            let empty = cg.b.build_int_compare(IntPredicate::SGE, lo, hi, "").s()?;
            cg.b.build_conditional_branch(empty, done, body).s()?;
            cg.b.position_at_end(body);
            let iphi = cg.b.build_phi(i64t, "i").s()?;
            let i = iphi.as_basic_value().into_int_value();
            // the record for this element: the one kept, or a new one
            let kept = cg.b.build_load(cg.ptr, spare, "").s()?.into_pointer_value();
            let none = cg.b.build_is_null(kept, "").s()?;
            let (mk, have) = (cg.ctx.append_basic_block(k, "rec_new"), cg.ctx.append_basic_block(k, "rec_have"));
            let pre = cg.b.get_insert_block().unwrap();
            cg.b.build_conditional_branch(none, mk, have).s()?;
            cg.b.position_at_end(mk);
            let nf_ = cg.recs_fn("mim_recs_record", &[cg.ptr.into()], Some(cg.ptr.into()));
            let fresh = cg.b.build_call(nf_, &[desc.into()], "").s()?.try_as_basic_value().basic().unwrap().into_pointer_value();
            cg.b.build_unconditional_branch(have).s()?;
            cg.b.position_at_end(have);
            let rphi = cg.b.build_phi(cg.ptr, "rec").s()?;
            rphi.add_incoming(&[(&kept, pre), (&fresh, mk)]);
            let r = rphi.as_basic_value().into_pointer_value();
            cg.b.build_store(spare, cg.ptr.const_null()).s()?;
            let at = cg.b.build_int_mul(i, i64t.const_int(nf, false), "").s()?;
            let fields = |cg: &Self, v: PointerValue<'ctx>| unsafe { cg.b.build_in_bounds_gep(cg.val_ty(), v, &[cg.ctx.i32_type().const_int(1, false)], "fields") };
            let rf = fields(cg, r).s()?;
            for j in 0..nf {
                let src = unsafe { cg.b.build_in_bounds_gep(i64t, data, &[cg.b.build_int_add(at, i64t.const_int(j, false), "").s()?], "").s()? };
                let x = cg.b.build_load(i64t, src, "").s()?;
                cg.b.build_store(unsafe { cg.b.build_in_bounds_gep(i64t, rf, &[i64t.const_int(j, false)], "").s()? }, x).s()?;
            }
            let q = cg.b.build_call(comp, &[r.into()], "").s()?.try_as_basic_value().basic().unwrap().into_pointer_value();
            let qf = fields(cg, q).s()?;
            for j in 0..nf {
                let x = cg.b.build_load(i64t, unsafe { cg.b.build_in_bounds_gep(i64t, qf, &[i64t.const_int(j, false)], "").s()? }, "").s()?;
                let dst = unsafe { cg.b.build_in_bounds_gep(i64t, data, &[cg.b.build_int_add(at, i64t.const_int(j, false), "").s()?], "").s()? };
                cg.b.build_store(dst, x).s()?;
            }
            let rc = cg.b.build_load(i64t, cg.b.build_struct_gep(cg.val_ty(), q, 0, "").s()?, "rc").s()?;
            inkwell::values::BasicValue::as_instruction_value(&rc).unwrap().set_atomic_ordering(inkwell::AtomicOrdering::Acquire).map_err(|e| e.to_string())?;
            let once = cg.b.build_int_compare(IntPredicate::EQ, rc.into_int_value(), i64t.const_int(1, false), "").s()?;
            let (keep, shared, next) = (cg.ctx.append_basic_block(k, "rec_keep"), cg.ctx.append_basic_block(k, "rec_shared"), cg.ctx.append_basic_block(k, "rec_next"));
            cg.b.build_conditional_branch(once, keep, shared).s()?;
            cg.b.position_at_end(keep);
            cg.b.build_store(spare, q).s()?;
            cg.b.build_unconditional_branch(next).s()?;
            // (held elsewhere too: its handles retained, it let go)
            cg.b.position_at_end(shared);
            let pf = cg.recs_fn("mim_recs_put", &[cg.ptr.into(), i64t.into(), i64t.into(), cg.ptr.into()], None);
            cg.b.build_call(pf, &[data.into(), i.into(), i64t.const_int(nf, false).into(), q.into()], "").s()?;
            cg.b.build_unconditional_branch(next).s()?;
            cg.b.position_at_end(next);
            let i1 = cg.b.build_int_nsw_add(i, i64t.const_int(1, false), "").s()?;
            let more = cg.b.build_int_compare(IntPredicate::SLT, i1, hi, "").s()?;
            let latch = cg.b.get_insert_block().unwrap();
            cg.b.build_conditional_branch(more, body, done).s()?;
            iphi.add_incoming(&[(&lo, entry), (&i1, latch)]);
            cg.b.position_at_end(done);
            // (the record kept: its block alone, its fields are the list's)
            let last = cg.b.build_load(cg.ptr, spare, "").s()?.into_pointer_value();
            let (fr, end) = (cg.ctx.append_basic_block(k, "rec_free"), cg.ctx.append_basic_block(k, "end"));
            cg.b.build_conditional_branch(cg.b.build_is_null(last, "").s()?, end, fr).s()?;
            cg.b.position_at_end(fr);
            let sf = cg.recs_fn("mim_recs_free_shell", &[cg.ptr.into()], None);
            cg.b.build_call(sf, &[last.into()], "").s()?;
            cg.b.build_unconditional_branch(end).s()?;
            cg.b.position_at_end(end);
            cg.b.build_return(None).s()?;
            Ok(())
        })?;
        let ctx = self.entry_alloca_ty(self.ptr.array_type(2).into(), "recs_ctx")?;
        let data = self.data_of(V::P(xs, false))?;
        self.b.build_store(ctx, data).s()?;
        let dp = unsafe { self.b.build_in_bounds_gep(self.ptr, ctx, &[i64t.const_int(1, false)], "").s()? };
        self.b.build_store(dp, desc).s()?;
        self.par_for(n, k, ctx)
    }

    /// An element handed to a map's function taking `pt`, as the function
    /// takes it.
    fn apply_arg(&self, x: V<'ctx>, pt: Ty) -> R<BasicMetadataValueEnum<'ctx>> {
        Ok(match pt {
            Ty::F64 => self.to_f64(x)?.into(),
            Ty::F32 | Ty::I32 | Ty::Int(_) => {
                let n = self.narrow_to(x, pt, "argument")?;
                self.basic(n).into()
            }
            Ty::Bool => self.truth(x)?.into(),
            // a complex number, in registers (its two parts)
            Ty::C64 | Ty::C128 => {
                let (re, im) = self.cplx_parts(x)?;
                let z = self.cplx_make(re, im, pt == Ty::C64)?;
                self.basic(z).into()
            }
            // a flat record in registers (read from the heap when it is there)
            Ty::Obj(_) | Ty::Tup(_) if let Some(fs) = self.flat(pt) => {
                // (an element of a list of these records: no check)
                let r = self.as_flat_in(x, pt, &fs, "argument", false)?;
                self.basic(r).into()
            }
            // a record, a string or a row of a list of lists, lent
            Ty::Obj(_) | Ty::Tup(_) | Ty::Arr(El::Char | El::I64 | El::F64 | El::U8 | El::Bool, 0) => self.basic(x).into(),
            _ => self.to_i64(x)?.into(),
        })
    }

    /// [`Self::recs_chain`] when every stage only changes number fields
    /// from the record's fields (`stages`: `Self::recs_field_stage`'s): each
    /// stage given the element's fields where they are, so no record is
    /// made or copied for it and no count is read; the fields a stage
    /// writes stay in registers for the next one.
    pub(crate) fn recs_chain_fields(&mut self, xs: PointerValue<'ctx>, n: IntValue<'ctx>, nf: u64, stages: &[FunctionValue<'ctx>]) -> R<()> {
        let i64t = self.ctx.i64_type();
        self.lambdas += 1;
        let ft = self.ctx.void_type().fn_type(&[self.ptr.into(), i64t.into(), i64t.into()], false);
        let k = self.module.add_function(&self.kernel_name(), ft, Some(Linkage::Internal));
        self.kernels.push(k.get_name().to_string_lossy().into_owned());
        self.in_new_fn(k, |cg| {
            let entry = cg.b.get_insert_block().ok_or("internal compiler error: no block")?;
            let ctxp = k.get_nth_param(0).unwrap().into_pointer_value();
            let lo = k.get_nth_param(1).unwrap().into_int_value();
            let hi = k.get_nth_param(2).unwrap().into_int_value();
            let data = cg.b.build_load(cg.ptr, ctxp, "data").s()?.into_pointer_value();
            let (body, done) = (cg.ctx.append_basic_block(k, "body"), cg.ctx.append_basic_block(k, "done"));
            let empty = cg.b.build_int_compare(IntPredicate::SGE, lo, hi, "").s()?;
            cg.b.build_conditional_branch(empty, done, body).s()?;
            cg.b.position_at_end(body);
            let iphi = cg.b.build_phi(i64t, "i").s()?;
            let i = iphi.as_basic_value().into_int_value();
            let at = cg.b.build_int_mul(i, i64t.const_int(nf, false), "").s()?;
            let el = unsafe { cg.b.build_in_bounds_gep(i64t, data, &[at], "").s()? };
            // (where a record's header would be before the fields: the
            // stages read and write only fields)
            let r = unsafe { cg.b.build_gep(cg.val_ty(), el, &[i64t.const_all_ones()], "fields_at").s()? };
            for st in stages {
                cg.b.build_call(*st, &[r.into()], "").s()?;
            }
            let i1 = cg.b.build_int_nsw_add(i, i64t.const_int(1, false), "").s()?;
            let more = cg.b.build_int_compare(IntPredicate::SLT, i1, hi, "").s()?;
            let latch = cg.b.get_insert_block().unwrap();
            cg.b.build_conditional_branch(more, body, done).s()?;
            iphi.add_incoming(&[(&lo, entry), (&i1, latch)]);
            cg.b.position_at_end(done);
            cg.b.build_return(None).s()?;
            Ok(())
        })?;
        let ctx = self.entry_alloca_ty(self.ptr.array_type(2).into(), "recs_ctx")?;
        let data = self.data_of(V::P(xs, false))?;
        self.b.build_store(ctx, data).s()?;
        self.par_for(n, k, ctx)
    }

    /// The version of the stage `k` (a function of one record of type
    /// `tid`, stored flat) for [`Self::recs_chain_fields`], when its body is
    /// `{ p with f: e, … }` of its parameter `p`, each `f` a number field
    /// and each `e` reading only `p`'s fields: `void (ptr record)`, the new
    /// values computed first and then written into the record's fields.
    pub(crate) fn recs_field_stage(&mut self, k: &Key, tid: usize) -> R<Option<FunctionValue<'ctx>>> {
        let p = self.p;
        let FnKind::User(d) = &p.fns[k.0].kind else { return Ok(None) };
        let spec = self.spec(k)?;
        let [prm] = d.params.as_slice() else { return Ok(None) };
        if !matches!(spec.params.as_slice(), [Ty::Obj(o)] if types::obj_tid(*o) == tid) || spec.ret != spec.params[0] || !d.body.stmts.is_empty() {
            return Ok(None);
        }
        let Some(ExprKind::With { base, fields }) = d.body.tail.as_deref().map(|t| &t.kind) else { return Ok(None) };
        if !matches!(&base.kind, ExprKind::Path(q) if q.len() == 1 && q[0] == prm.name) {
            return Ok(None);
        }
        let mut writes = Vec::new();
        for (name, x, _) in fields {
            let Some(i) = p.types[tid].field_index(name) else { return Ok(None) };
            let Some(el) = self.raw_field(tid, None, i) else { return Ok(None) };
            let want = match el {
                El::I64 => Ty::I64,
                El::F64 => Ty::F64,
                El::Bool => Ty::Bool,
                _ => return Ok(None),
            };
            if !fields_only(&prm.name, x) || spec.exprs.get(&id(x)) != Some(&want) {
                return Ok(None);
            }
            writes.push((i, el, x));
        }
        let name = format!("{}$fields", p.fn_path(k.0).join("::"));
        if let Some(f) = self.module.get_function(&name) {
            return Ok(Some(f));
        }
        let f = self.module.add_function(&name, self.ctx.void_type().fn_type(&[self.ptr.into()], false), Some(Linkage::Internal));
        let always = self.ctx.create_enum_attribute(inkwell::attributes::Attribute::get_named_enum_kind_id("alwaysinline"), 0);
        f.add_attribute(inkwell::attributes::AttributeLoc::Function, always);
        // (the stage's own types and module, for its expressions)
        let saved = (self.cur_spec.replace(spec.clone()), self.cur_mod, self.cur_fid, self.cur_key.replace(k.clone()), std::mem::take(&mut self.move_at));
        self.cur_mod = p.fns[k.0].module;
        self.cur_fid = Some(k.0);
        let r = self.in_new_fn(f, |cg| {
            let rp = f.get_nth_param(0).unwrap().into_pointer_value();
            let slot = cg.entry_alloca(spec.params[0], &prm.name)?;
            cg.b.build_store(slot, rp).s()?;
            cg.scopes = vec![vec![Local { name: prm.name.clone(), slot, ty: spec.params[0], owned: false, mutable: false, moves: false, range: None }]];
            let mut vals = Vec::new();
            for (i, el, x) in &writes {
                vals.push((*i, *el, cg.expr(x)?));
            }
            for (i, el, v) in vals {
                let fp = cg.slot_ptr(rp, i)?;
                cg.store_raw(fp, v, el)?;
            }
            cg.b.build_return(None).s()?;
            Ok(())
        });
        (self.cur_spec, self.cur_mod, self.cur_fid, self.cur_key, self.move_at) = saved;
        r?;
        Ok(Some(f))
    }

    /// A runtime function of flat records (MIM_RECS), declared on first use.
    fn recs_fn(&self, name: &str, params: &[inkwell::types::BasicMetadataTypeEnum<'ctx>], ret: Option<BasicTypeEnum<'ctx>>) -> FunctionValue<'ctx> {
        self.module.get_function(name).unwrap_or_else(|| {
            let ft = match ret {
                Some(t) => t.fn_type(params, false),
                None => self.ctx.void_type().fn_type(params, false),
            };
            self.module.add_function(name, ft, Some(Linkage::External))
        })
    }

    /// The fields of a record type that can be stored flat (a record of
    /// the program's own, not generic, each field a number, a truth value
    /// or a value on the heap): how many. None on a target whose pointers
    /// are not 64 bits (wasm32): a field holds a handle in 8 bytes, where
    /// the runtime reads a handle in a pointer's (`ui_terminal` on wasm32
    /// read its rows' handles at the wrong places).
    pub(crate) fn recs_fields(&self, tid: usize) -> Option<u64> {
        if self.size.get_bit_width() != 64 {
            return None;
        }
        let td = self.p.types.get(tid)?;
        let mimic_syntax::ast::TypeKind::Record(fs) = &td.decl.kind else { return None };
        if !td.decl.params.is_empty() || fs.is_empty() || fs.len() > 64 {
            return None;
        }
        for (k, (_, ft, _)) in fs.iter().enumerate() {
            let t = types::ann_in(self.p, td.module, ft)?;
            let ok = match t {
                Ty::I64 | Ty::F64 | Ty::Bool => self.raw_field(tid, None, k).is_some(),
                Ty::Arr(..) | Ty::Obj(_) | Ty::Map(_) => self.raw_field(tid, None, k).is_none(),
                _ => false,
            };
            if !ok {
                return None;
            }
        }
        Some(fs.len() as u64)
    }

    /// Element `i` of the flat records at `data` (`nf` fields each), lent
    /// as a record: its fields copied into the one this thread lends (a
    /// new one when the function it went to kept the last).
    fn recs_lend(&self, data: PointerValue<'ctx>, i: IntValue<'ctx>, tid: usize, nf: u64) -> R<V<'ctx>> {
        let i64t = self.ctx.i64_type();
        let f = self.cur_fn.ok_or("internal compiler error: records outside a function")?;
        // (the record lent: a slot of this function, none at its start)
        let entry = f.get_first_basic_block().unwrap();
        let tmp = self.ctx.create_builder();
        match entry.get_first_instruction() {
            Some(x) => tmp.position_before(&x),
            None => tmp.position_at_end(entry),
        }
        let slot = tmp.build_alloca(self.ptr, "lent").s()?;
        tmp.build_store(slot, self.ptr.const_null()).s()?;
        let cur = self.b.build_load(self.ptr, slot, "lent").s()?.into_pointer_value();
        let none = self.b.build_is_null(cur, "").s()?;
        let (check, get, have) = (self.ctx.append_basic_block(f, "lend_check"), self.ctx.append_basic_block(f, "lend_get"), self.ctx.append_basic_block(f, "lend_have"));
        self.b.build_conditional_branch(none, get, check).s()?;
        self.b.position_at_end(check);
        let rc = self.b.build_load(i64t, self.b.build_struct_gep(self.val_ty(), cur, 0, "").s()?, "rc").s()?;
        inkwell::values::BasicValue::as_instruction_value(&rc).unwrap().set_atomic_ordering(inkwell::AtomicOrdering::Acquire).map_err(|e| e.to_string())?;
        let once = self.b.build_int_compare(IntPredicate::EQ, rc.into_int_value(), i64t.const_int(1, false), "").s()?;
        let check_end = self.b.get_insert_block().unwrap();
        self.b.build_conditional_branch(once, have, get).s()?;
        self.b.position_at_end(get);
        let desc = self.desc(tid, None);
        let lf = self.recs_fn("mim_recs_lend", &[self.ptr.into(), self.ptr.into()], Some(self.ptr.into()));
        let got = self.b.build_call(lf, &[cur.into(), desc.into()], "").s()?.try_as_basic_value().basic().unwrap().into_pointer_value();
        self.b.build_store(slot, got).s()?;
        let get_end = self.b.get_insert_block().unwrap();
        self.b.build_unconditional_branch(have).s()?;
        self.b.position_at_end(have);
        let phi = self.b.build_phi(self.ptr, "lent").s()?;
        phi.add_incoming(&[(&cur, check_end), (&got, get_end)]);
        let r = phi.as_basic_value().into_pointer_value();
        let fields = unsafe { self.b.build_in_bounds_gep(self.val_ty(), r, &[self.ctx.i32_type().const_int(1, false)], "fields").s()? };
        let at = self.b.build_int_mul(i, i64t.const_int(nf, false), "").s()?;
        for k in 0..nf {
            let src = unsafe { self.b.build_in_bounds_gep(i64t, data, &[self.b.build_int_add(at, i64t.const_int(k, false), "").s()?], "").s()? };
            let x = self.b.build_load(i64t, src, "").s()?;
            let dst = unsafe { self.b.build_in_bounds_gep(i64t, fields, &[i64t.const_int(k, false)], "").s()? };
            self.b.build_store(dst, x).s()?;
        }
        Ok(V::P(r, false))
    }

    pub(crate) fn data_of(&mut self, v: V<'ctx>) -> R<BasicValueEnum<'ctx>> {
        let vt = self.val_ty();
        let p = self.basic(v).into_pointer_value();
        Ok(unsafe { self.b.build_in_bounds_gep(vt, p, &[self.ctx.i32_type().const_int(1, false)], "data").s()? }.into())
    }

    /// The runtime's chunk size (a global it sets once).
    /// The runtime's thread count (a global it sets once).
    pub(crate) fn threads(&mut self) -> R<IntValue<'ctx>> {
        let i64t = self.ctx.i64_type();
        let g = self.module.get_global("mim_threads").unwrap_or_else(|| {
            let g = self.module.add_global(i64t, None, "mim_threads");
            g.set_linkage(Linkage::External);
            g
        });
        let p = self.gaddr(g);
        Ok(self.b.build_load(i64t, p, "threads").s()?.into_int_value())
    }

    pub(crate) fn grain(&mut self) -> R<IntValue<'ctx>> {
        let i64t = self.ctx.i64_type();
        let g = self.module.get_global("mim_grain").unwrap_or_else(|| {
            let g = self.module.add_global(i64t, None, "mim_grain");
            g.set_linkage(Linkage::External);
            g
        });
        let p = self.gaddr(g);
        Ok(self.b.build_load(i64t, p, "grain").s()?.into_int_value())
    }

    /// Length and data of a vector a kernel reads: straight from its header
    /// when it is a vector of `el`; anything else is reported by the runtime.
    pub(crate) fn vec_header(&mut self, v: V<'ctx>, el: El) -> R<(IntValue<'ctx>, BasicValueEnum<'ctx>)> {
        self.vec_header_rank(v, el, 1)
    }

    /// [`Cg::vec_header`] of an array of `rank` (a matrix's elements, in
    /// order, follow its header as a list's do).
    pub(crate) fn vec_header_rank(&mut self, v: V<'ctx>, el: El, want_rank: u32) -> R<(IntValue<'ctx>, BasicValueEnum<'ctx>)> {
        let i64t = self.ctx.i64_type();
        let i32t = self.ctx.i32_type();
        let hdr = self.ctx.struct_type(&[i64t.into(), i32t.into(), i32t.into(), i64t.into(), self.ptr.into()], false);
        let p = self.basic(v).into_pointer_value();
        // (plain loads: see index_fast)
        let load = |cg: &Self, k: u32, t: BasicTypeEnum<'ctx>| -> R<BasicValueEnum<'ctx>> {
            let fp = cg.b.build_struct_gep(hdr, p, k, "").s()?;
            let v = cg.b.build_load(t, fp, "").s()?;
            cg.tbaa(v, "header")?;
            Ok(v)
        };
        let dtype = load(self, 1, i32t.into())?.into_int_value();
        let rank = load(self, 2, i32t.into())?.into_int_value();
        // a list of records holds handles (an empty list has no elements to read)
        let want = if matches!(el, El::Obj(_) | El::Str | El::Tup(_) | El::Rows(_)) { 4 } else { dtype_of(el) };
        let mut ok_t = self.b.build_int_compare(IntPredicate::EQ, dtype, i32t.const_int(want as u64, false), "").s()?;
        if want == 4 {
            let n = load(self, 3, i64t.into())?.into_int_value();
            let empty = self.b.build_int_compare(IntPredicate::EQ, n, i64t.const_zero(), "").s()?;
            ok_t = self.b.build_or(ok_t, empty, "").s()?;
        }
        let ok_r = self.b.build_int_compare(IntPredicate::EQ, rank, i32t.const_int(want_rank as u64, false), "").s()?;
        let ok = self.b.build_and(ok_t, ok_r, "").s()?;
        let f = self.cur_fn.unwrap();
        let bad = self.ctx.append_basic_block(f, "vec_bad");
        let good = self.ctx.append_basic_block(f, "vec_ok");
        self.b.build_conditional_branch(ok, good, bad).s()?;
        self.b.position_at_end(bad);
        self.call_rt("mim_vec_len", &[p.into(), self.i32c(want)])?; // reports it
        self.b.build_unreachable().s()?;
        self.b.position_at_end(good);
        let len = load(self, 3, i64t.into())?.into_int_value();
        // the elements always follow the header (alloc in mimic_rt.c)
        let data = unsafe { self.b.build_in_bounds_gep(self.val_ty(), p, &[i32t.const_int(1, false)], "data").s()? };
        Ok((len, data.into()))
    }

    /// Run kernel `k` over `0..n`: directly when it is one chunk (no thread
    /// pool, no locks), else through the runtime's parallel loop.
    /// A scan's second pass: one direct call over everything when `one`
    /// (one chunk), else the usual parallel loop.
    fn scan_for(&mut self, n: IntValue<'ctx>, grain: IntValue<'ctx>, k: FunctionValue<'ctx>, ctx: PointerValue<'ctx>, one: IntValue<'ctx>) -> R<()> {
        let f = self.cur_fn.unwrap();
        let direct = self.ctx.append_basic_block(f, "scan_direct");
        let split = self.ctx.append_basic_block(f, "scan_split");
        let done = self.ctx.append_basic_block(f, "scan_done");
        self.b.build_conditional_branch(one, direct, split).s()?;
        self.b.position_at_end(direct);
        self.b.build_call(k, &[ctx.into(), self.ctx.i64_type().const_zero().into(), n.into()], "").s()?;
        self.b.build_unconditional_branch(done).s()?;
        self.b.position_at_end(split);
        self.par_for_grain(n, grain, k, ctx)?;
        self.b.build_unconditional_branch(done).s()?;
        self.b.position_at_end(done);
        Ok(())
    }

    fn par_for(&mut self, n: IntValue<'ctx>, k: FunctionValue<'ctx>, ctx: PointerValue<'ctx>) -> R<()> {
        let grain = self.grain()?;
        self.par_for_with(n, grain, k, ctx, false)
    }

    /// par_for in chunks of `grain` (the kernel must count chunks the same way)
    fn par_for_grain(&mut self, n: IntValue<'ctx>, grain: IntValue<'ctx>, k: FunctionValue<'ctx>, ctx: PointerValue<'ctx>) -> R<()> {
        self.par_for_with(n, grain, k, ctx, true)
    }

    fn par_for_with(&mut self, n: IntValue<'ctx>, grain: IntValue<'ctx>, k: FunctionValue<'ctx>, ctx: PointerValue<'ctx>, explicit: bool) -> R<()> {
        let one = self.b.build_int_compare(IntPredicate::SLE, n, grain, "").s()?;
        let f = self.cur_fn.unwrap();
        let direct = self.ctx.append_basic_block(f, "k_direct");
        let pooled = self.ctx.append_basic_block(f, "k_pool");
        let done = self.ctx.append_basic_block(f, "k_done");
        self.b.build_conditional_branch(one, direct, pooled).s()?;
        self.b.position_at_end(direct);
        self.b.build_call(k, &[ctx.into(), self.ctx.i64_type().const_zero().into(), n.into()], "").s()?;
        self.b.build_unconditional_branch(done).s()?;
        self.b.position_at_end(pooled);
        if explicit {
            // (chunks of `grain`, each thread a contiguous run of them)
            self.call_rt("mim_par_for_contig", &[n.into(), grain.into(), self.fn_addr(k).into(), ctx.into()])?;
        } else {
            self.call_rt("mim_par_for", &[n.into(), self.fn_addr(k).into(), ctx.into()])?;
        }
        self.b.build_unconditional_branch(done).s()?;
        self.b.position_at_end(done);
        Ok(())
    }

    /// A buffer for one partial result per chunk: on the stack for up to 64
    /// chunks, else on the heap. Returns it and whether it came from the heap.
    pub(crate) fn partials_buf(&mut self, nc: IntValue<'ctx>, bytes: IntValue<'ctx>) -> R<(PointerValue<'ctx>, IntValue<'ctx>)> {
        let i64t = self.ctx.i64_type();
        let stack = self.entry_array_of(i64t.array_type(65))?;
        let heap = self.b.build_int_compare(IntPredicate::SGT, nc, i64t.const_int(64, false), "").s()?;
        let f = self.cur_fn.unwrap();
        let pre = self.b.get_insert_block().unwrap();
        let big = self.ctx.append_basic_block(f, "parts_heap");
        let done = self.ctx.append_basic_block(f, "parts_done");
        self.b.build_conditional_branch(heap, big, done).s()?;
        self.b.position_at_end(big);
        let m = self.call_malloc(bytes)?;
        let big_end = self.b.get_insert_block().unwrap();
        self.b.build_unconditional_branch(done).s()?;
        self.b.position_at_end(done);
        let phi = self.b.build_phi(self.ptr, "parts").s()?;
        phi.add_incoming(&[(&stack, pre), (&m, big_end)]);
        Ok((phi.as_basic_value().into_pointer_value(), heap))
    }

    pub(crate) fn free_partials(&mut self, p: PointerValue<'ctx>, heap: IntValue<'ctx>) -> R<()> {
        let f = self.cur_fn.unwrap();
        let yes = self.ctx.append_basic_block(f, "parts_free");
        let done = self.ctx.append_basic_block(f, "parts_freed");
        self.b.build_conditional_branch(heap, yes, done).s()?;
        self.b.position_at_end(yes);
        self.call_free(p)?;
        self.b.build_unconditional_branch(done).s()?;
        self.b.position_at_end(done);
        Ok(())
    }

    fn call_malloc(&self, bytes: IntValue<'ctx>) -> R<PointerValue<'ctx>> {
        let f = self.module.get_function("malloc").unwrap_or_else(|| {
            self.module.add_function("malloc", self.ptr.fn_type(&[self.size.into()], false), Some(Linkage::External))
        });
        // the byte count is computed in 64 bits; size_t may be narrower (wasm32)
        let bytes =
            if self.size.get_bit_width() < 64 { self.b.build_int_truncate(bytes, self.size, "").s()? } else { bytes };
        Ok(self.b.build_call(f, &[bytes.into()], "").s()?.try_as_basic_value().basic().unwrap().into_pointer_value())
    }

    fn call_free(&self, p: PointerValue<'ctx>) -> R<()> {
        let f = self.module.get_function("free").unwrap_or_else(|| {
            self.module.add_function("free", self.ctx.void_type().fn_type(&[self.ptr.into()], false), Some(Linkage::External))
        });
        self.b.build_call(f, &[p.into()], "").s()?;
        Ok(())
    }

    // ---- lazy lets ------------------------------------------------------

    /// May `let name = value` stay unmaterialised? Only when `value` is a
    /// fusible expression over immutable inputs (cheap and pure to recompute)
    /// and every later use of `name` sits inside a fused expression.
    /// A map (`⍳ k ¨ (j => …)`, whose function may stop the program: a read
    /// out of range) too when it is read once, where it is always reached,
    /// with nothing done before that read that the program would show (see
    /// [`Self::read_once_first`]): a neighbourhood of 25 read once by `g × nb
    /// ▷ +/` is then summed as it is read, never made per pixel.
    pub(crate) fn lazy_candidate(&mut self, name: &str, value: &Expr, rest: &[Stmt], tail: Option<&Expr>) -> bool {
        if !self.is_fae(value) || !(self.trivially_pure(value) || (matches!(&value.kind, ExprKind::Prim { prim: Prim::Each, .. }) && self.read_once_first(name, rest, tail))) {
            return false;
        }
        // (a loop after it may change what it reads, or read it at every
        // turn: computed where it is bound)
        if rest.iter().any(|s| matches!(s, Stmt::While { .. })) || super::owned::in_loop(name, rest, tail) {
            return false;
        }
        // substituted at every use: once, or cheap enough to compute again
        // (else a chain `b = a × a`, `c = b × b`, … doubles at each step)
        let mut roots = Vec::new();
        super::owned::block_roots(rest, tail, &mut roots);
        let mut uses = 0;
        for r in &roots {
            r.walk(&mut |x| {
                if matches!(&x.kind, ExprKind::Path(p) if p.len() == 1 && p[0] == name) {
                    uses += 1;
                }
            });
        }
        if uses > 1 && self.lazy_size(value) > 8 {
            return false;
        }
        self.lazies.push((name.to_string(), value as *const Expr));
        let ok = rest.iter().all(|s| self.stmt_uses_ok(name, s)) && tail.is_none_or(|t| self.uses_ok(name, t, false));
        self.lazies.pop();
        ok
    }

    /// How many operations `e` is, lazy lets in it substituted.
    fn lazy_size(&self, e: &Expr) -> usize {
        let mut n = 0;
        e.walk(&mut |x| {
            n += match &x.kind {
                ExprKind::Path(p) if p.len() == 1 => self.lazy_expr(&p[0]).map_or(1, |inner| self.lazy_size(inner)),
                _ => 1,
            };
        });
        n
    }

    /// Is `name` read exactly once in `rest`/`tail`, never under a branch
    /// (`if`, `match`, `and`/`or`'s right side, a loop's body, a function
    /// value), with no effect (a print, a call of a function with effects)
    /// in the statements up to the one reading it, that one included? Then a failure inside
    /// the value read there is reported at that read, before anything the
    /// program shows, as it would be where the value is bound (a failure of
    /// another part of the same computation may come first).
    fn read_once_first(&self, name: &str, rest: &[Stmt], tail: Option<&Expr>) -> bool {
        let names = |x: &Expr| matches!(&x.kind, ExprKind::Path(p) if p.len() == 1 && p[0] == name);
        // count the reads; `cond`: one is under a branch (or in a form not
        // looked into, which counts as one)
        fn reads(e: &Expr, under: bool, n: &mut usize, cond: &mut bool, names: &dyn Fn(&Expr) -> bool) {
            let mut go = |x: &Expr, u: bool| reads(x, u, n, cond, names);
            if names(e) {
                *n += 1;
                *cond |= under;
                return;
            }
            match &e.kind {
                ExprKind::If { cond: c, then, els } => {
                    go(c, under);
                    then.walk(&mut |x| {
                        if names(x) {
                            go(x, true);
                        }
                    });
                    if let Some(x) = els {
                        go(x, true);
                    }
                }
                ExprKind::Binary { op: BinOp::And | BinOp::Or, lhs, rhs } => {
                    go(lhs, under);
                    go(rhs, true);
                }
                ExprKind::Binary { lhs, rhs, .. } | ExprKind::Index { base: lhs, index: rhs } => {
                    go(lhs, under);
                    go(rhs, under);
                }
                ExprKind::Unary { expr, .. } | ExprKind::Field { base: expr, .. } => go(expr, under),
                ExprKind::Prim { args, .. } | ExprKind::Array(args) | ExprKind::Tuple(args) => args.iter().for_each(|a| go(a, under)),
                ExprKind::Call { callee, args } => {
                    go(callee, under);
                    args.iter().for_each(|a| go(a, under));
                }
                ExprKind::Block(b) => {
                    for st in &b.stmts {
                        match st {
                            Stmt::Let { value, .. } | Stmt::LetTuple { value, .. } | Stmt::Expr(value) => go(value, under),
                            other => {
                                let one = Block { stmts: vec![other.clone()], tail: None, span: b.span };
                                one.walk(&mut |x| {
                                    if names(x) {
                                        go(x, true);
                                    }
                                });
                            }
                        }
                    }
                    if let Some(t) = &b.tail {
                        go(t, under);
                    }
                }
                // (a match, a function value, anything else: a read in it
                // is taken as under a branch)
                _ => e.walk(&mut |x| {
                    if names(x) {
                        *n += 1;
                        *cond = true;
                    }
                }),
            }
        }
        let (mut n, mut cond) = (0usize, false);
        let body = Block { stmts: rest.to_vec(), tail: tail.map(|t| Box::new(t.clone())), span: tail.map_or(mimic_syntax::Span::default(), |t| t.span) };
        let whole = Expr { kind: ExprKind::Block(body), span: mimic_syntax::Span::default() };
        reads(&whole, false, &mut n, &mut cond, &names);
        if n != 1 || cond || super::owned::in_loop(name, rest, tail) {
            return false;
        }
        // nothing with effects before the read: every statement up to the
        // one that reads it (that one included) free of effects
        let pure = |e: &Expr| self.purity.expr_is_pure(self.p, self.cur_mod, self.cur_fid, e);
        let mentions = |e: &Expr| {
            let mut hit = false;
            e.walk(&mut |x| hit |= names(x));
            hit
        };
        for st in rest {
            let (value, last) = match st {
                Stmt::Let { value, .. } | Stmt::LetTuple { value, .. } | Stmt::Expr(value) => (value, mentions(value)),
                _ => return false,
            };
            if !pure(value) {
                return false;
            }
            if last {
                return true;
            }
        }
        tail.is_some_and(pure)
    }

    fn trivially_pure(&self, e: &Expr) -> bool {
        match &e.kind {
            ExprKind::Int(_) | ExprKind::Float(_) | ExprKind::Bool(_) => true,
            ExprKind::Path(p) => {
                p.len() == 1 && (self.lazy_expr(&p[0]).is_some() || self.lookup(&p[0]).is_some_and(|l| !l.mutable))
            }
            ExprKind::Binary { lhs, rhs, .. } => self.trivially_pure(lhs) && self.trivially_pure(rhs),
            ExprKind::Unary { expr, .. } => self.trivially_pure(expr),
            // (`≢ b` too: a variable's length, read again at each use, is
            // the same; `(⍳ (≢ b)) % 255 + 1` was made as a list of its own)
            ExprKind::Prim { prim: Prim::Iota | Prim::Range | Prim::Reverse | Prim::Take | Prim::Drop | Prim::Len, args } => args.iter().all(|a| self.trivially_pure(a)),
            _ => false,
        }
    }

    fn stmt_uses_ok(&self, name: &str, s: &Stmt) -> bool {
        match s {
            Stmt::Let { value, .. } | Stmt::Expr(value) | Stmt::LetTuple { value, .. } => self.uses_ok(name, value, false),
            Stmt::Assign { name: n, index, value, .. } => n != name && index.as_ref().is_none_or(|i| self.uses_ok(name, i, false)) && self.uses_ok(name, value, false),
            Stmt::Return(e, _) => e.as_ref().is_none_or(|e| self.uses_ok(name, e, false)),
            Stmt::LetElse { value, els, .. } => self.uses_ok(name, value, false) && self.block_uses_ok(name, els),
            Stmt::While { cond, body, .. } => self.uses_ok(name, cond, false) && self.block_uses_ok(name, body),
            Stmt::Break(_) => true,
        }
    }

    fn block_uses_ok(&self, name: &str, b: &Block) -> bool {
        b.stmts.iter().all(|s| self.stmt_uses_ok(name, s)) && b.tail.as_ref().is_none_or(|t| self.uses_ok(name, t, false))
    }

    /// Does every occurrence of `name` inside `e` sit where fusion substitutes it?
    fn uses_ok(&self, name: &str, e: &Expr, fused_pos: bool) -> bool {
        match &e.kind {
            ExprKind::Path(p) => !(p.len() == 1 && p[0] == name) || fused_pos,
            ExprKind::Binary { lhs, rhs, .. } => {
                let f = self.is_fae(e);
                self.uses_ok(name, lhs, f) && self.uses_ok(name, rhs, f)
            }
            ExprKind::Unary { expr, .. } => self.uses_ok(name, expr, self.is_fae(e)),
            ExprKind::Prim { prim: Prim::Sum | Prim::Product | Prim::Maximum | Prim::Minimum | Prim::Len, args } => {
                self.uses_ok(name, &args[0], self.is_fae(&args[0]))
            }
            ExprKind::Prim { prim: Prim::Reverse | Prim::Take | Prim::Drop, args } => {
                let f = self.is_fae(e);
                self.uses_ok(name, &args[0], f) && args[1..].iter().all(|a| self.uses_ok(name, a, false))
            }
            ExprKind::Prim { args, .. } | ExprKind::Array(args) | ExprKind::Tuple(args) => args.iter().all(|a| self.uses_ok(name, a, false)),
            ExprKind::Call { callee, args } => self.uses_ok(name, callee, false) && args.iter().all(|a| self.uses_ok(name, a, false)),
            ExprKind::Index { base, index } => self.uses_ok(name, base, false) && self.uses_ok(name, index, false),
            ExprKind::If { cond, then, els } => {
                self.uses_ok(name, cond, false) && self.block_uses_ok(name, then) && els.as_ref().is_none_or(|x| self.uses_ok(name, x, false))
            }
            ExprKind::Block(b) | ExprKind::Unsafe(b) => self.block_uses_ok(name, b),
            ExprKind::Field { base, .. } => self.uses_ok(name, base, false),
            ExprKind::Record { fields, .. } => fields.iter().all(|(_, v, _)| self.uses_ok(name, v, false)),
            ExprKind::With { base, fields } => self.uses_ok(name, base, false) && fields.iter().all(|(_, v, _)| self.uses_ok(name, v, false)),
            ExprKind::Match { scrut, arms } => {
                self.uses_ok(name, scrut, false)
                    && arms.iter().all(|a| a.guard.as_ref().is_none_or(|g| self.uses_ok(name, g, false)) && self.uses_ok(name, &a.body, false))
            }
            ExprKind::Interp(parts) => parts.iter().all(|p| match p {
                InterpPart::Expr(x) => self.uses_ok(name, x, false),
                InterpPart::Text(_) => true,
            }),
            // a lambda capturing `name` needs it as a real variable (unless a
            // parameter of the same name hides it)
            ExprKind::Lambda { params, body } => params.iter().any(|p| p == name) || self.uses_ok(name, body, false),
            ExprKind::Map(kvs) => kvs.iter().all(|(k, v)| self.uses_ok(name, k, false) && self.uses_ok(name, v, false)),
            _ => true,
        }
    }
}

/// A list of lists whose rows are lists of numbers (of any length).
fn num_rows(t: Ty) -> bool {
    matches!(t, Ty::Arr(El::Rows(id), _) if matches!(types::rows_of(id), Ty::Arr(El::I64 | El::F64 | El::U8 | El::Bool, _)))
}

/// Whether `f` (defined) writes no memory but its own stack slots (see
/// `reads_only`); `seen`: functions found so already (recursion is fine).
fn fn_reads_only<'ctx>(m: &inkwell::module::Module<'ctx>, f: FunctionValue<'ctx>, seen: &mut std::collections::HashSet<String>, depth: u32) -> bool {
    use inkwell::values::BasicValue as _;
    use inkwell::values::InstructionOpcode as Op;
    let name = f.get_name().to_string_lossy().into_owned();
    if f.count_basic_blocks() == 0 || depth == 0 {
        return false;
    }
    if !seen.insert(name) {
        return true;
    }
    for bb in f.get_basic_blocks() {
        let mut inst = bb.get_first_instruction();
        while let Some(i) = inst {
            inst = i.get_next_instruction();
            match i.get_opcode() {
                Op::Store => {
                    let to = i.get_operand(1).and_then(|o| o.value()).and_then(|v| v.as_instruction_value());
                    if !to.is_some_and(|t| t.get_opcode() == Op::Alloca) {
                        return false;
                    }
                }
                Op::Call => {
                    // (the callee, the call's last operand: a function by name)
                    let callee = i.get_operand(i.get_num_operands() - 1).and_then(|o| o.value()).filter(|v| v.is_pointer_value());
                    let Some(gn) = callee.map(|v| v.into_pointer_value().get_name().to_string_lossy().into_owned()) else { return false };
                    let Some(g) = m.get_function(&gn) else { return false };
                    let fine = if let Some(intr) = gn.strip_prefix("llvm.") {
                        // (not the ones writing memory: copies, fills, masked
                        // and scattered stores)
                        !(intr.starts_with("mem") || intr.contains("store") || intr.contains("scatter"))
                    } else {
                        matches!(gn.as_str(), "mim_index_fail" | "mim_panic" | "mim_panic_at" | "mim_at_fail") || fn_reads_only(m, g, seen, depth - 1)
                    };
                    if !fine {
                        return false;
                    }
                }
                Op::AtomicRMW | Op::AtomicCmpXchg | Op::Fence | Op::Invoke | Op::CallBr | Op::VAArg => return false,
                _ => {}
            }
        }
    }
    true
}

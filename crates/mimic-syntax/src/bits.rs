//! Bit syntax: `⟪version: 4, length: 16, rest: bytes⟫` (the word spelling
//! `<<…>>`, the digraphs `\(` `\)`), bytes built and matched in one
//! expression.
//!
//! The parser writes each form as nodes every pass already knows:
//!
//! - a build is a list of bytes, `{ let __bits0: [u8] = [b0 b1 …]; … }`,
//!   each byte the segments' bits shifted and masked into place, each value
//!   checked to fit its segment first, `bytes` segments joined by `concat`;
//! - a pattern in a `match` arm (or `if let`) is a name for the whole value
//!   and a guard: the length checked once for every segment of a fixed
//!   place and once after each `bytes(n)`, then the literal segments and
//!   the arm's own guard; the arm's body starts by reading the named
//!   segments, each one or a few byte reads shifted and masked;
//! - `let ⟪…⟫ = data` is the same checks as statements, each stopping the
//!   program with what it expected and what it found (or running the
//!   `else` block), then the reads.
//!
//! Segments are packed bit after bit, most significant first; the whole is
//! whole bytes, and a `bytes` segment starts on a byte.

use super::*;

thread_local! {
    static FRESH: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// A name for a value the rewrite keeps in a local variable. Numbered from
/// 0 again at each item of a file's top level ([`fresh_restart`]): the names
/// are a function's locals, and a parse of the file's module blocks each on
/// a thread of its own numbers them as a parse of the whole file does.
pub(crate) fn fresh(what: &str) -> String {
    let n = FRESH.get();
    FRESH.set(n + 1);
    format!("__{what}{n}")
}

/// [`fresh`] names from 0 again (a new top-level item).
pub(crate) fn fresh_restart() {
    FRESH.set(0);
}

/// What a segment holds.
#[derive(Clone, Debug)]
pub(crate) enum Spec {
    /// `n`, `uN`, `iN`, `u16le`: a whole number of `w` bits
    Int { w: u32, signed: bool, le: bool },
    /// `f32`, `f64`, `f32le`, `f64le`
    Float { w: u32, le: bool },
    /// `bytes(n)`: n bytes
    Bytes(Expr),
    /// `bytes`: the rest (a pattern), the whole list or text (a build)
    Rest,
    /// `"IHDR"`: these bytes
    Text(Vec<u8>),
}

#[derive(Clone, Debug)]
pub(crate) enum Val {
    Wild,
    Bind(String),
    Lit(i64),
    Expr(Expr),
}

#[derive(Clone, Debug)]
pub(crate) struct Seg {
    pub val: Val,
    pub spec: Spec,
    pub span: Span,
}

#[derive(Clone, Debug)]
pub(crate) struct BitPat {
    pub segs: Vec<Seg>,
    /// Names bound after the segments: a record segment's record, made of
    /// its fields' segments (`h: Ipv4`)
    pub post: Vec<(String, Expr)>,
    /// Names bound before a segment (its index) of a binary built: a
    /// record segment's value, computed once for all its fields
    pub pre: Vec<(usize, String, Expr)>,
    pub span: Span,
}

/// `u4`, `i12`, `u16le`, `f32`, `f64le`, `bytes`: a segment type.
pub(crate) fn spec_of(name: &str) -> Option<Spec> {
    let (base, le) = match name.strip_suffix("le") {
        Some(b) => (b, true),
        None => (name, false),
    };
    if let Some(d) = base.strip_prefix('f') {
        return match d {
            "32" => Some(Spec::Float { w: 32, le }),
            "64" => Some(Spec::Float { w: 64, le }),
            _ => None,
        };
    }
    let signed = match base.chars().next()? {
        'u' => false,
        'i' => true,
        _ => return None,
    };
    let digits = &base[1..];
    if digits.is_empty() || !digits.chars().all(|c| c.is_ascii_digit()) || digits.starts_with('0') {
        return None;
    }
    let w: u32 = digits.parse().ok()?;
    Some(Spec::Int { w, signed, le })
}

/// The sized type holding a segment's values.
fn int_ty(w: u32, signed: bool) -> &'static str {
    match (w, signed) {
        (..=8, false) => "u8",
        (..=16, false) => "u16",
        (..=32, false) => "u32",
        (_, false) => "u64",
        (..=8, true) => "i8",
        (..=16, true) => "i16",
        (..=32, true) => "i32",
        (_, true) => "i64",
    }
}

// ---- nodes ----------------------------------------------------------------

fn e(kind: ExprKind, span: Span) -> Expr {
    Expr { kind, span }
}
fn int(i: i64, s: Span) -> Expr {
    e(ExprKind::Int(i), s)
}
fn path(n: &str, s: Span) -> Expr {
    e(ExprKind::Path(n.split("::").map(String::from).collect()), s)
}
fn bin(op: BinOp, a: Expr, b: Expr) -> Expr {
    let s = a.span;
    e(ExprKind::Binary { op, lhs: Box::new(a), rhs: Box::new(b) }, s)
}
fn call(f: &str, args: Vec<Expr>, s: Span) -> Expr {
    e(ExprKind::Call { callee: Box::new(path(f, s)), args }, s)
}
fn len(b: &str, s: Span) -> Expr {
    e(ExprKind::Prim { prim: Prim::Len, args: vec![path(b, s)] }, s)
}
fn add(a: Expr, k: i64) -> Expr {
    if k == 0 {
        return a;
    }
    match a.kind {
        ExprKind::Int(i) => int(i + k, a.span),
        _ => {
            let s = a.span;
            bin(BinOp::Add, a, int(k, s))
        }
    }
}
fn block(stmts: Vec<Stmt>, tail: Expr) -> Expr {
    let s = tail.span;
    e(ExprKind::Block(Block { stmts, tail: Some(Box::new(tail)), span: s }), s)
}
fn let_(name: &str, ty: Option<&str>, value: Expr) -> Stmt {
    let s = value.span;
    Stmt::Let { name: name.into(), mutable: false, ty: ty.map(|t| ty_of(t, s)), value, span: s }
}
pub(crate) fn ty_of(t: &str, s: Span) -> Type {
    match t.strip_prefix('[').and_then(|t| t.strip_suffix(']')) {
        Some(el) => Type::Array(Box::new(Type::Named(el.into(), s)), s),
        None => Type::Named(t.into(), s),
    }
}
fn if_(cond: Expr, then: Expr, els: Option<Expr>) -> Expr {
    let s = cond.span;
    let then = Block { stmts: Vec::new(), tail: Some(Box::new(then)), span: s };
    e(ExprKind::If { cond: Box::new(cond), then, els: els.map(Box::new) }, s)
}
fn interp(parts: Vec<InterpPart>, s: Span) -> Expr {
    e(ExprKind::Interp(parts), s)
}

/// `b[i]` for an index that is `base + k`.
fn byte_at(b: &str, base: &Option<Expr>, k: i64, s: Span) -> Expr {
    let i = match base {
        Some(x) => add(x.clone(), k),
        None => int(k, s),
    };
    e(ExprKind::Index { base: Box::new(path(b, s)), index: Box::new(i) }, s)
}

/// The place of a segment: a byte offset known only when running (or none)
/// plus a number of bits known now.
#[derive(Clone)]
struct Place {
    base: Option<Expr>,
    bits: u64,
}

impl Place {
    fn bytes(&self, s: Span) -> Expr {
        let k = (self.bits / 8) as i64;
        match &self.base {
            Some(x) => add(x.clone(), k),
            None => int(k, s),
        }
    }
}

fn err(span: Span, msg: impl Into<String>) -> Diag {
    Diag::new(&C::BAD_BITS, msg, span)
}

/// Check a segment's width.
fn check_width(w: u32, span: Span) -> Result<(), Diag> {
    if w == 0 || w > 64 {
        return Err(err(span, format!("a segment is 1 to 64 bits wide, not {w}")));
    }
    Ok(())
}

/// Check a little-endian segment: whole bytes, starting on a byte (`at`:
/// the bits before it).
fn check_le(spec: &Spec, at: u64, span: Span) -> Result<(), Diag> {
    if let Spec::Int { w, le: true, .. } = spec
        && !w.is_multiple_of(8)
    {
        return Err(err(span, format!("little-endian segments are whole bytes: `{w}` bits is not")));
    }
    if matches!(spec, Spec::Int { le: true, .. } | Spec::Float { le: true, .. }) && !at.is_multiple_of(8) {
        return Err(err(span, format!("a little-endian segment starts on a byte: this one starts {} bits into one", at % 8)));
    }
    Ok(())
}

/// Read a whole number of `w` bits at `at` (big-endian unless `le`).
fn read_int(b: &str, at: &Place, w: u32, signed: bool, le: bool, s: Span) -> Result<Expr, Diag> {
    let shift = (at.bits % 8) as u32;
    let nb = (shift + w).div_ceil(8);
    if nb > 8 {
        return Err(err(s, format!("a {w}-bit segment {shift} bits into a byte spans more than 8 bytes; start it on a byte")));
    }
    let first = (at.bits / 8) as i64;
    let mut acc: Option<Expr> = None;
    for j in 0..nb {
        let byte = byte_at(b, &at.base, first + j as i64, s);
        let up = if le { 8 * j } else { 8 * (nb - 1 - j) };
        let part = if up == 0 { byte } else { bin(BinOp::Shl, byte, int(up as i64, s)) };
        acc = Some(match acc {
            None => part,
            Some(a) => bin(BinOp::BitOr, a, part),
        });
    }
    let mut v = acc.expect("a byte at least");
    let down = nb * 8 - shift - w;
    if down > 0 {
        v = bin(BinOp::UShr, v, int(down as i64, s));
    }
    if w < 64 && (shift > 0 || !w.is_multiple_of(8)) {
        v = bin(BinOp::BitAnd, v, int((1i64 << w) - 1, s));
    }
    if signed && w < 64 {
        let k = int(64 - w as i64, s);
        v = bin(BinOp::Shr, bin(BinOp::Shl, v, k.clone()), k);
    }
    Ok(v)
}

/// One step of matching: a length needed, a name bound, a truth tested.
enum Step {
    /// `≢ b >= n` (bytes), with what to say when it is not
    Need(Expr),
    /// the whole list is exactly `n` bytes
    Exact(Expr),
    Bind(String, Option<&'static str>, Expr),
    /// a literal segment: the value read and the one expected
    Test(Expr, i64, String),
    /// a length read from the data is not negative
    NonNeg(String),
    /// `≢ b - at >= n`: the `n` bytes from `at` are there (no sum that
    /// could pass the largest number); with the fixed bytes after them,
    /// `≢ b - at - after >= n`, one test for both
    Room(Expr, String, i64),
    /// `≢ b >= n` after a `Room` that tested it already: a check of its
    /// own only where each test says what failed (`let ⟪…⟫ = data`)
    NeedAfter(Expr),
}

/// The steps that match `pat` against the list named `b`.
fn steps(b: &str, pat: &BitPat) -> Result<Vec<Step>, Diag> {
    let s = pat.span;
    let mut out = Vec::new();
    let mut at = Place { base: None, bits: 0 };
    // the length known to be there: the place of the last `Need`
    let mut needed_to = 0u64;
    let n = pat.segs.len();
    // the fixed part from `at` on, up to the next `bytes(n)` or the end
    let fixed_len = |from: usize| -> u64 {
        let mut bits = 0u64;
        for seg in &pat.segs[from..] {
            match &seg.spec {
                Spec::Int { w, .. } | Spec::Float { w, .. } => bits += *w as u64,
                Spec::Text(t) => bits += 8 * t.len() as u64,
                Spec::Bytes(_) | Spec::Rest => break,
            }
        }
        bits
    };
    let mut i = 0;
    let mut has_rest = false;
    while i < n {
        let seg = &pat.segs[i];
        // a run of fixed segments: one length check for all of them
        if needed_to <= at.bits && !matches!(seg.spec, Spec::Bytes(_) | Spec::Rest) {
            let run = fixed_len(i);
            let end = at.bits + run;
            if !end.is_multiple_of(8) && pat.segs[i..].iter().any(|g| matches!(g.spec, Spec::Bytes(_) | Spec::Rest)) {
                return Err(err(seg.span, "a `bytes` segment starts on a byte: the segments before it are not whole bytes"));
            }
            out.push(Step::Need(Place { base: at.base.clone(), bits: end.div_ceil(8) * 8 }.bytes(s)));
            needed_to = end;
        }
        match &seg.spec {
            Spec::Int { w, signed, le } => {
                check_width(*w, seg.span)?;
                check_le(&seg.spec, at.bits, seg.span)?;
                let v = read_int(b, &at, *w, *signed, *le, seg.span)?;
                match &seg.val {
                    Val::Bind(name) => out.push(Step::Bind(name.clone(), Some(int_ty(*w, *signed)), v)),
                    Val::Lit(k) => out.push(Step::Test(v, *k, format!("segment {} ({})", i + 1, seg_name(&seg.spec)))),
                    Val::Wild => {}
                    Val::Expr(_) => unreachable!("patterns hold names and literals"),
                }
                at.bits += *w as u64;
            }
            Spec::Float { w, le } => {
                check_le(&seg.spec, at.bits, seg.span)?;
                let v = read_int(b, &at, *w, false, *le, seg.span)?;
                if let Val::Bind(name) = &seg.val {
                    let f = if *w == 32 { "math::from_bits32" } else { "math::from_bits" };
                    out.push(Step::Bind(name.clone(), None, call(f, vec![v], seg.span)));
                }
                at.bits += *w as u64;
            }
            Spec::Text(t) => {
                for (j, c) in t.iter().enumerate() {
                    let v = byte_at(b, &at.base, (at.bits / 8) as i64 + j as i64, seg.span);
                    if !at.bits.is_multiple_of(8) {
                        return Err(err(seg.span, "text in a bit pattern starts on a byte"));
                    }
                    out.push(Step::Test(v, *c as i64, format!("byte {} of {:?}", j, String::from_utf8_lossy(t))));
                }
                at.bits += 8 * t.len() as u64;
            }
            Spec::Bytes(size) => {
                if !at.bits.is_multiple_of(8) {
                    return Err(err(seg.span, "a `bytes` segment starts on a byte: the segments before it are not whole bytes"));
                }
                let sz = fresh("bits_n");
                out.push(Step::Bind(sz.clone(), Some("i64"), size.clone()));
                out.push(Step::NonNeg(sz.clone()));
                let start = at.bytes(seg.span);
                let after = fixed_len(i + 1);
                out.push(Step::Room(start.clone(), sz.clone(), after.div_ceil(8) as i64));
                let end = bin(BinOp::Add, start.clone(), path(&sz, seg.span));
                // the bytes are there, and what follows up to the next length
                if !after.is_multiple_of(8) && pat.segs[i + 1..].iter().any(|g| matches!(g.spec, Spec::Bytes(_) | Spec::Rest)) {
                    return Err(err(seg.span, "a `bytes` segment starts on a byte: the segments before it are not whole bytes"));
                }
                let next_base = fresh("bits_at");
                out.push(Step::Bind(next_base.clone(), Some("i64"), end));
                // (the bytes themselves and what follows: `Room`)
                if after > 0 {
                    out.push(Step::NeedAfter(add(path(&next_base, seg.span), after.div_ceil(8) as i64)));
                }
                if let Val::Bind(name) = &seg.val {
                    let r = e(ExprKind::Prim { prim: Prim::Range, args: vec![start, path(&next_base, seg.span)] }, seg.span);
                    out.push(Step::Bind(name.clone(), None, e(ExprKind::Index { base: Box::new(path(b, seg.span)), index: Box::new(r) }, seg.span)));
                }
                at = Place { base: Some(path(&next_base, seg.span)), bits: 0 };
                needed_to = after;
            }
            Spec::Rest => {
                if i + 1 != n {
                    return Err(err(seg.span, "`bytes` without a length is the rest: the last segment of a pattern"));
                }
                if !at.bits.is_multiple_of(8) {
                    return Err(err(seg.span, "a `bytes` segment starts on a byte: the segments before it are not whole bytes"));
                }
                if let Val::Bind(name) = &seg.val {
                    let r = e(ExprKind::Prim { prim: Prim::Range, args: vec![at.bytes(seg.span), len(b, seg.span)] }, seg.span);
                    out.push(Step::Bind(name.clone(), None, e(ExprKind::Index { base: Box::new(path(b, seg.span)), index: Box::new(r) }, seg.span)));
                }
                has_rest = true;
            }
        }
        i += 1;
    }
    if !at.bits.is_multiple_of(8) {
        return Err(err(s, format!("a bit pattern is whole bytes: this one ends {} bits into a byte", at.bits % 8)));
    }
    if !has_rest {
        out.push(Step::Exact(at.bytes(s)));
    }
    for (n, v) in &pat.post {
        out.push(Step::Bind(n.clone(), None, v.clone()));
    }
    Ok(out)
}

fn seg_name(spec: &Spec) -> String {
    match spec {
        Spec::Int { w, signed, le } => format!("{}{w}{}", if *signed { 'i' } else { 'u' }, if *le { "le" } else { "" }),
        Spec::Float { w, le } => format!("f{w}{}", if *le { "le" } else { "" }),
        Spec::Bytes(_) => "bytes(…)".into(),
        Spec::Rest => "bytes".into(),
        Spec::Text(_) => "text".into(),
    }
}

/// The guard of an arm (`true` when everything matches, the arm's own
/// guard last) and the statements binding its names for the body.
pub(crate) fn lower_arm(b: &str, pat: &BitPat, guard: Option<Expr>) -> Result<(Expr, Vec<Stmt>), Diag> {
    let steps = steps(b, pat)?;
    let s = pat.span;
    let mut binds = Vec::new();
    for st in &steps {
        if let Step::Bind(n, t, v) = st {
            binds.push(let_(n, *t, v.clone()));
        }
    }
    let mut g = guard.unwrap_or(e(ExprKind::Bool(true), s));
    for st in steps.into_iter().rev() {
        g = match st {
            Step::Need(n) => bin(BinOp::And, bin(BinOp::Ge, len(b, s), n), g),
            Step::Exact(n) => bin(BinOp::And, bin(BinOp::Eq, len(b, s), n), g),
            Step::Test(v, k, _) => bin(BinOp::And, bin(BinOp::Eq, v, int(k, s)), g),
            Step::NonNeg(n) => bin(BinOp::And, bin(BinOp::Ge, path(&n, s), int(0, s)), g),
            Step::Room(at, n, after) => bin(BinOp::And, room(b, &at, &n, after, s), g),
            Step::NeedAfter(_) => g,
            // (only what is read after it: a length, a test, the arm's
            // guard; the body binds the names again)
            Step::Bind(n, t, v) if mentions(&g, &n) => block(vec![let_(&n, t, v)], g),
            Step::Bind(..) => g,
        };
    }
    Ok((g, binds))
}

/// `let ⟪…⟫ = data` (`els`: its `else` block): the statements after
/// `let b = data`, each check stopping the program (or running `els`).
pub(crate) fn lower_let(b: &str, pat: &BitPat, els: Option<Block>) -> Result<Vec<Stmt>, Diag> {
    let s = pat.span;
    // (the names are not bound when the `else` runs: it must leave, as
    // `let … else` on an option)
    if let Some(bl) = &els
        && !leaves(bl)
    {
        return Err(Diag::new(&C::ELSE_MUST_RETURN, "the `else` block of a bit `let … else` must leave: end it with `return`, `break` or `panic(…)`", bl.span)
            .note("it runs when the bytes do not match, so the pattern's names have no value after it"));
    }
    let line = s.line;
    let fail = |msg: Vec<InterpPart>| -> Expr {
        match &els {
            Some(bl) => e(ExprKind::Block(bl.clone()), s),
            None => {
                let mut parts = vec![InterpPart::Text(format!("the bit pattern on line {line} does not match: "))];
                parts.extend(msg);
                call("panic", vec![interp(parts, s)], s)
            }
        }
    };
    let n_given = || InterpPart::Expr(len(b, s));
    let mut out = Vec::new();
    for st in steps(b, pat)? {
        match st {
            Step::Need(n) => {
                let msg = vec![n_given(), InterpPart::Text(" bytes given, it needs at least ".into()), InterpPart::Expr(n.clone())];
                out.push(Stmt::Expr(if_(bin(BinOp::Lt, len(b, s), n), fail(msg), None)));
            }
            Step::Exact(n) => {
                let msg = vec![n_given(), InterpPart::Text(" bytes given, it takes exactly ".into()), InterpPart::Expr(n.clone()), InterpPart::Text(" (end it with `rest: bytes` to allow more)".into())];
                out.push(Stmt::Expr(if_(bin(BinOp::Ne, len(b, s), n), fail(msg), None)));
            }
            Step::Test(v, k, what) => {
                let msg = vec![InterpPart::Text(format!("{what}: expected {k}, found ")), InterpPart::Expr(v.clone())];
                out.push(Stmt::Expr(if_(bin(BinOp::Ne, v, int(k, s)), fail(msg), None)));
            }
            Step::NonNeg(n) => {
                let msg = vec![InterpPart::Text("a `bytes(n)` length is negative: ".into()), InterpPart::Expr(path(&n, s))];
                out.push(Stmt::Expr(if_(bin(BinOp::Lt, path(&n, s), int(0, s)), fail(msg), None)));
            }
            Step::Room(at, n, _) => {
                let msg = vec![n_given(), InterpPart::Text(" bytes given, a `bytes(n)` segment from byte ".into()), InterpPart::Expr(at.clone()), InterpPart::Text(" takes ".into()), InterpPart::Expr(path(&n, s))];
                out.push(Stmt::Expr(if_(bin(BinOp::Lt, bin(BinOp::Sub, len(b, s), at.clone()), path(&n, s)), fail(msg), None)));
            }
            Step::NeedAfter(n) => {
                let msg = vec![n_given(), InterpPart::Text(" bytes given, it needs at least ".into()), InterpPart::Expr(n.clone())];
                out.push(Stmt::Expr(if_(bin(BinOp::Lt, len(b, s), n), fail(msg), None)));
            }
            Step::Bind(n, t, v) => out.push(let_(&n, t, v)),
        }
    }
    Ok(out)
}

/// Whether a block always leaves where it ends: `return`, `break` or a
/// call of `panic` last.
fn leaves(bl: &Block) -> bool {
    let panics = |x: &Expr| matches!(&x.kind, ExprKind::Call { callee, .. } if matches!(&callee.kind, ExprKind::Path(p) if p.len() == 1 && p[0] == "panic"));
    match (&bl.tail, bl.stmts.last()) {
        (Some(t), _) => panics(t),
        (None, Some(Stmt::Return(..) | Stmt::Break(_))) => true,
        (None, Some(Stmt::Expr(x))) => panics(x),
        _ => false,
    }
}

/// `⟪…⟫` as a value: a new `[u8]`.
pub(crate) fn lower_build(pat: &BitPat) -> Result<Expr, Diag> {
    let s = pat.span;
    // pieces: runs of whole bytes (a list literal) and `bytes` segments
    let mut pieces: Vec<Expr> = Vec::new();
    let mut stmts: Vec<Stmt> = Vec::new();
    // the current run: its bytes, each an expression OR-ed together
    let mut run: Vec<Option<Expr>> = Vec::new();
    let mut bits = 0u64; // bits in the current run
    let flush = |run: &mut Vec<Option<Expr>>, bits: &mut u64, pieces: &mut Vec<Expr>, stmts: &mut Vec<Stmt>, span: Span| -> Result<(), Diag> {
        if !(*bits).is_multiple_of(8) {
            return Err(err(span, format!("a `bytes` segment starts on a byte: the segments before it end {} bits into one", *bits % 8)));
        }
        if run.is_empty() {
            return Ok(());
        }
        // (the bytes written out: `bytes::from([…])`, joined with the
        // other pieces into one list where it is built)
        let elems = run.drain(..).map(|x| x.unwrap_or_else(|| int(0, span))).collect();
        let _ = stmts;
        pieces.push(call("bytes::from", vec![e(ExprKind::Array(elems), span)], span));
        *bits = 0;
        Ok(())
    };
    for (k, seg) in pat.segs.iter().enumerate() {
        for (_, n, x) in pat.pre.iter().filter(|p| p.0 == k) {
            stmts.push(let_(n, None, x.clone()));
        }
        let value = match &seg.val {
            Val::Expr(x) => x.clone(),
            Val::Lit(k) => int(*k, seg.span),
            Val::Bind(n) => path(n, seg.span),
            Val::Wild if matches!(seg.spec, Spec::Text(_)) => int(0, seg.span),
            Val::Wild => return Err(err(seg.span, "`_` is for patterns; a binary built needs a value in each segment")),
        };
        match &seg.spec {
            Spec::Int { w, signed, le } => {
                check_width(*w, seg.span)?;
                check_le(&seg.spec, bits, seg.span)?;
                // the value, checked to fit
                let v = fresh("bits_v");
                let sp = seg.span;
                stmts.push(let_(&v, Some("i64"), value));
                if *w < 64 {
                    // (a `u63` holds every number not negative: no top)
                    let (lo, hi) = if *signed { (-(1i64 << (w - 1)), Some(1i64 << (w - 1))) } else { (0, (*w < 63).then(|| 1i64 << w)) };
                    let below = bin(BinOp::Lt, path(&v, sp), int(lo, sp));
                    let bad = match hi {
                        Some(hi) => bin(BinOp::Or, below, bin(BinOp::Ge, path(&v, sp), int(hi, sp))),
                        None => below,
                    };
                    let msg = vec![InterpPart::Text(format!("{} {} segment cannot hold ", if *signed { "an" } else { "a" }, seg_name(&seg.spec))), InterpPart::Expr(path(&v, sp))];
                    stmts.push(Stmt::Expr(if_(bad, call("panic", vec![interp(msg, sp)], sp), None)));
                }
                // (a signed value: its two's complement bits)
                let v = if *signed && *w < 64 {
                    let m = fresh("bits_v");
                    stmts.push(let_(&m, Some("i64"), bin(BinOp::BitAnd, path(&v, sp), int((1i64 << w) - 1, sp))));
                    m
                } else {
                    v
                };
                put_bits(&mut run, bits, *w, *le, &v, seg.span);
                bits += *w as u64;
            }
            Spec::Float { w, le } => {
                check_le(&seg.spec, bits, seg.span)?;
                let v = fresh("bits_v");
                let f = if *w == 32 { "math::to_bits32" } else { "math::to_bits" };
                stmts.push(let_(&v, Some("i64"), call(f, vec![value], seg.span)));
                put_bits(&mut run, bits, *w, *le, &v, seg.span);
                bits += *w as u64;
            }
            Spec::Text(t) => {
                if !bits.is_multiple_of(8) {
                    return Err(err(seg.span, "text in a binary starts on a byte"));
                }
                for c in t {
                    run.push(Some(int(*c as i64, seg.span)));
                }
                bits += 8 * t.len() as u64;
            }
            Spec::Bytes(size) => {
                flush(&mut run, &mut bits, &mut pieces, &mut stmts, seg.span)?;
                let v = fresh("bits_b");
                stmts.push(let_(&v, Some("[u8]"), value));
                let msg = vec![
                    InterpPart::Text("a `bytes(n)` segment of ".into()),
                    InterpPart::Expr(size.clone()),
                    InterpPart::Text(" bytes was given ".into()),
                    InterpPart::Expr(len(&v, seg.span)),
                ];
                let stop = call("panic", vec![interp(msg, seg.span)], seg.span);
                stmts.push(Stmt::Expr(if_(bin(BinOp::Ne, len(&v, seg.span), size.clone()), stop, None)));
                pieces.push(path(&v, seg.span));
            }
            Spec::Rest => {
                flush(&mut run, &mut bits, &mut pieces, &mut stmts, seg.span)?;
                let v = fresh("bits_b");
                stmts.push(let_(&v, Some("[u8]"), value));
                pieces.push(path(&v, seg.span));
            }
        }
    }
    if !bits.is_multiple_of(8) {
        return Err(err(s, format!("a binary is whole bytes: this one ends {} bits into a byte", bits % 8)));
    }
    flush(&mut run, &mut bits, &mut pieces, &mut stmts, s)?;
    // (one piece of bytes written out: a list of bytes made at once)
    if pieces.len() == 1
        && let ExprKind::Call { args, .. } = &pieces[0].kind
        && let [arr @ Expr { kind: ExprKind::Array(_), .. }] = args.as_slice()
    {
        let out = fresh("bits_out");
        stmts.push(let_(&out, Some("[u8]"), arr.clone()));
        return Ok(block(stmts, path(&out, s)));
    }
    let mut it = pieces.into_iter();
    let first = match it.next() {
        Some(p) => p,
        None => {
            let z = fresh("bits_run");
            stmts.push(let_(&z, Some("[u8]"), e(ExprKind::Array(Vec::new()), s)));
            path(&z, s)
        }
    };
    let whole = it.fold(first, |a, p| call("concat", vec![a, p], s));
    let out = fresh("bits_out");
    stmts.push(let_(&out, Some("[u8]"), whole));
    Ok(block(stmts, path(&out, s)))
}

/// OR the `w` bits of the value named `v` into the run's bytes, from bit
/// `at` of the run on.
fn put_bits(run: &mut Vec<Option<Expr>>, at: u64, w: u32, le: bool, v: &str, s: Span) {
    let end = at + w as u64;
    while (run.len() as u64) * 8 < end {
        run.push(None);
    }
    let first = (at / 8) as usize;
    let last = ((end - 1) / 8) as usize;
    for (j, slot) in run[first..=last].iter_mut().enumerate() {
        let j = j as u32;
        // the bits of this byte: the value shifted so they land at its place
        let part = if le {
            let down = 8 * j;
            let x = if down == 0 { path(v, s) } else { bin(BinOp::UShr, path(v, s), int(down as i64, s)) };
            bin(BinOp::BitAnd, x, int(255, s))
        } else {
            // the value's lowest bit sits at bit `end - 1` of the run
            let byte_end = (first as u64 + j as u64 + 1) * 8; // bit just past this byte
            let shift = byte_end as i64 - end as i64; // > 0: the value moves left
            let x = if shift > 0 {
                bin(BinOp::Shl, path(v, s), int(shift, s))
            } else if shift < 0 {
                bin(BinOp::UShr, path(v, s), int(-shift, s))
            } else {
                path(v, s)
            };
            bin(BinOp::BitAnd, x, int(255, s))
        };
        *slot = Some(match slot.take() {
            None => part,
            Some(a) => bin(BinOp::BitOr, a, part),
        });
    }
}

/// A `match` with arms of bit patterns (each already a name, a guard and a
/// body: [`lower_arm`]) as a chain of `if`s over the value, bound once:
/// the Mimic IR compiles that, and a `match` on a list it leaves to the old
/// path. The arms after the first one of another kind stay a `match`
/// (one `_` or name: its body).
pub(crate) fn chain(scrut: Expr, arms: Vec<Arm>, info: &[Option<ArmInfo>], span: Span) -> Result<Expr, Diag> {
    let bit: Vec<bool> = info.iter().map(Option::is_some).collect();
    let bit = bit.as_slice();
    let first = arms.iter().zip(bit).find(|(_, b)| **b).map(|(a, _)| match &a.pat {
        Pattern::Bind(n, _) => n.clone(),
        _ => unreachable!("a bit arm is a name"),
    });
    let m = first.expect("a bit arm");
    let mut stmts = vec![let_(&m, None, scrut)];
    for (a, b) in arms.iter().zip(bit) {
        if let (true, Pattern::Bind(n, _)) = (b, &a.pat)
            && *n != m
        {
            stmts.push(let_(n, None, path(&m, span)));
        }
    }
    // from the end: what runs when no arm before it matched
    let mut rest: Option<Expr> = None;
    let k = bit.iter().rposition(|b| *b).expect("a bit arm");
    let tail: Vec<Arm> = arms[k + 1..].to_vec();
    if !tail.is_empty() {
        rest = Some(match tail.as_slice() {
            [a] if a.guard.is_none() && matches!(a.pat, Pattern::Wild(_)) => a.body.clone(),
            [a] if a.guard.is_none() && matches!(a.pat, Pattern::Bind(..)) => {
                let Pattern::Bind(n, _) = &a.pat else { unreachable!() };
                block(vec![let_(n, None, path(&m, span))], a.body.clone())
            }
            _ => e(ExprKind::Match { scrut: Box::new(path(&m, span)), arms: tail }, span),
        });
    }
    for ((a, b), inf) in arms[..=k].iter().zip(&bit[..=k]).zip(&info[..=k]).rev() {
        // a bit arm whose fallback is small (the last arm's `_ => -1`):
        // its tests nested, each field read once, the fallback written at
        // each test that fails
        if let Some(inf) = inf {
            let fall = rest.clone().unwrap_or_else(|| no_arm(span));
            // (written inside the pattern's names: only when it reads none
            // of them, `_ => seven()` after `⟪seven: 8⟫` meaning the function)
            let names: Vec<String> = steps(&inf.name, &inf.pat)?.into_iter().filter_map(|st| if let Step::Bind(n, ..) = st { Some(n) } else { None }).collect();
            if small(&fall) && !names.iter().any(|n| mentions(&fall, n)) {
                rest = Some(lower_nested(&inf.name, &inf.pat, inf.guard.clone(), inf.body.clone(), &fall, &m)?);
                continue;
            }
        }
        let guard = a.guard.clone().unwrap_or(e(ExprKind::Bool(true), span));
        let body = if *b {
            a.body.clone()
        } else {
            match &a.pat {
                Pattern::Wild(_) => a.body.clone(),
                Pattern::Bind(n, _) => block(vec![let_(n, None, path(&m, span))], a.body.clone()),
                // another kind of arm between bit arms: a match of its own
                _ => {
                    let mut arms = vec![a.clone()];
                    arms.push(Arm { pat: Pattern::Wild(span), guard: None, body: rest.clone().unwrap_or_else(|| no_arm(span)), span });
                    rest = Some(e(ExprKind::Match { scrut: Box::new(path(&m, span)), arms }, span));
                    continue;
                }
            }
        };
        let guard = if !*b && let Pattern::Bind(n, _) = &a.pat {
            block(vec![let_(n, None, path(&m, span))], guard)
        } else {
            guard
        };
        rest = Some(if_(guard, body, Some(rest.take().unwrap_or_else(|| no_arm(span)))));
    }
    Ok(block(stmts, rest.expect("an arm")))
}

/// A bit arm before `lower_arm` wrote it: its name for the value, its
/// pattern, its own guard and its body.
#[derive(Clone, Debug)]
pub(crate) struct ArmInfo {
    pub name: String,
    pub pat: BitPat,
    pub guard: Option<Expr>,
    pub body: Expr,
}

/// An expression cheap to write more than once: a value, a name, or a
/// call of such (`None`, `-1`, `Err("short")`).
fn small(x: &Expr) -> bool {
    match &x.kind {
        ExprKind::Int(_) | ExprKind::Float(_) | ExprKind::Str(_) | ExprKind::Bool(_) | ExprKind::Path(_) => true,
        ExprKind::Unary { expr, .. } => small(expr),
        ExprKind::Call { callee, args } => small(callee) && args.len() <= 3 && args.iter().all(small),
        ExprKind::Block(b) => b.stmts.is_empty() && b.tail.as_deref().is_some_and(small),
        _ => false,
    }
}

/// A bit arm as nested tests, each segment read once: a test that fails
/// gives `fall`. `m` names the value matched (bound by the chain); the
/// arm's own name for it is bound to it first.
fn lower_nested(name: &str, pat: &BitPat, guard: Option<Expr>, body: Expr, fall: &Expr, m: &str) -> Result<Expr, Diag> {
    let s = pat.span;
    let mut inner = match guard {
        Some(g) => if_(g, body, Some(fall.clone())),
        None => body,
    };
    // (each test as early as the names it reads allow, never before the
    // length test that covers the bytes it reads; then consecutive tests
    // one `if` of `and`s and consecutive names one block: few levels)
    let mut order: Vec<Step> = Vec::new();
    for st in steps(name, pat)? {
        if let Step::Bind(..) = st {
            order.push(st);
            continue;
        }
        let cond = test_of(&st, name, s);
        let mut at = order.len();
        while at > 0 && matches!(&order[at - 1], Step::Bind(n, ..) if !mentions(&cond, n)) {
            at -= 1;
        }
        order.insert(at, st);
    }
    let mut k = order.len();
    while k > 0 {
        if let Step::Bind(..) = order[k - 1] {
            let mut lets = Vec::new();
            while k > 0 && let Step::Bind(n, t, v) = &order[k - 1] {
                lets.push(let_(n, *t, v.clone()));
                k -= 1;
            }
            lets.reverse();
            inner = block(lets, inner);
        } else {
            let mut conds = Vec::new();
            while k > 0 && !matches!(order[k - 1], Step::Bind(..)) {
                conds.push(test_of(&order[k - 1], name, s));
                k -= 1;
            }
            conds.reverse();
            let c = conds.into_iter().reduce(|a, b| bin(BinOp::And, a, b)).expect("a test");
            inner = if_(c, inner, Some(fall.clone()));
        }
    }
    // (`name` is bound to the value by the chain, before its arms)
    let _ = m;
    Ok(inner)
}

/// No arm of a `match` on bytes matched.
fn no_arm(s: Span) -> Expr {
    call("panic", vec![e(ExprKind::Str(format!("no arm of the match on line {} matches these bytes", s.line)), s)], s)
}

/// Whether `e` reads the variable `name`.
fn mentions(e: &Expr, name: &str) -> bool {
    let mut found = false;
    e.walk(&mut |x| {
        if let ExprKind::Path(p) = &x.kind
            && p.len() == 1
            && p[0] == name
        {
            found = true;
        }
    });
    found
}

/// `type Name = { field: type, … }` in the tokens, every field's type a
/// name (a record a binary may use as one of its segments).
pub(crate) fn scan_records(toks: &[crate::lexer::Token]) -> Vec<(String, Vec<(String, String)>)> {
    use crate::lexer::Tok;
    let mut out = Vec::new();
    let mut i = 0;
    while i + 3 < toks.len() {
        if let (Tok::Type, Tok::Ident(name), Tok::Assign, Tok::LBrace) = (&toks[i].tok, &toks[i + 1].tok, &toks[i + 2].tok, &toks[i + 3].tok) {
            let mut j = i + 4;
            let mut fields = Vec::new();
            let ok = loop {
                while matches!(toks.get(j).map(|t| &t.tok), Some(Tok::Newline | Tok::Comma)) {
                    j += 1;
                }
                match (toks.get(j).map(|t| &t.tok), toks.get(j + 1).map(|t| &t.tok), toks.get(j + 2).map(|t| &t.tok)) {
                    (Some(Tok::RBrace), ..) => break true,
                    (Some(Tok::Ident(f)), Some(Tok::Colon), Some(Tok::Ident(t))) => {
                        fields.push((f.to_string(), t.to_string()));
                        j += 3;
                    }
                    _ => break false,
                }
            };
            if ok && !fields.is_empty() {
                out.push((name.to_string(), fields));
            }
            i = j;
        }
        i += 1;
    }
    out
}

/// A record `rec` as segments: each field at its type's width, in
/// declaration order. Matched, its fields are bound to hidden names and the
/// record made of them after the segments (`post`); built, each field of
/// the value is written.
pub(crate) fn record_segs(rec: &str, fields: &[(String, String)], val: Val, span: Span, segs: &mut Vec<Seg>, post: &mut Vec<(String, Expr)>, pre: &mut Vec<(usize, String, Expr)>) -> Result<(), Diag> {
    let mut made = Vec::new();
    // (a record computed, `mk(): P`: once, before its first field)
    let val = match val {
        Val::Expr(x) if !matches!(x.kind, ExprKind::Path(_)) => {
            let n = fresh("bits_r");
            pre.push((segs.len(), n.clone(), x));
            Val::Expr(path(&n, span))
        }
        v => v,
    };
    for (f, t) in fields {
        let spec = match spec_of(t) {
            Some(s @ (Spec::Int { .. } | Spec::Float { .. })) => s,
            _ => return Err(err(span, format!("`{rec}` is a segment only when its fields are whole numbers or floats: `{f}` is a `{t}`"))),
        };
        let v = match &val {
            Val::Bind(_) => {
                let n = fresh("bits_f");
                made.push((f.clone(), path(&n, span), span));
                Val::Bind(n)
            }
            Val::Wild => Val::Wild,
            Val::Lit(_) => return Err(err(span, format!("a `{rec}` segment holds a record, not a number"))),
            // (a name: computed ones are bound to one above)
            Val::Expr(x) => Val::Expr(e(ExprKind::Field { base: Box::new(x.clone()), name: f.clone() }, span)),
        };
        segs.push(Seg { val: v, spec, span });
    }
    if let Val::Bind(name) = val {
        post.push((name, e(ExprKind::Record { path: vec![rec.to_string()], fields: made }, span)));
    }
    Ok(())
}

/// A test step as a truth value.
fn test_of(st: &Step, b: &str, s: Span) -> Expr {
    match st {
        Step::Need(n) => bin(BinOp::Ge, len(b, s), n.clone()),
        Step::Exact(n) => bin(BinOp::Eq, len(b, s), n.clone()),
        Step::Test(v, k, _) => bin(BinOp::Eq, v.clone(), int(*k, s)),
        Step::NonNeg(n) => bin(BinOp::Ge, path(n, s), int(0, s)),
        Step::Room(at, n, after) => room(b, at, n, *after, s),
        Step::NeedAfter(_) => e(ExprKind::Bool(true), s),
        Step::Bind(..) => e(ExprKind::Bool(true), s),
    }
}

/// `≢ b - at >= n`: room for `n` bytes from `at`; and `after` bytes
/// more, `≢ b - at - after >= n` (the left side only small numbers apart
/// from the length, never wrapping; `n` is any number not negative).
fn room(b: &str, at: &Expr, n: &str, after: i64, s: Span) -> Expr {
    let left = bin(BinOp::Sub, len(b, s), at.clone());
    let left = if after == 0 { left } else { bin(BinOp::Sub, left, int(after, s)) };
    bin(BinOp::Ge, left, path(n, s))
}

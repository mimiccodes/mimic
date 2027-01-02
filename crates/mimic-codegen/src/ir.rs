//! LLVM from the Mimic IR (crate mimic-ir), for the functions it covers;
//! everything else is compiled from the syntax tree as before. The
//! operators, calls and conversions are this code generator's own, so a
//! function gives the same results either way.
//!
//! Every function the IR covers goes through it (what it does not cover
//! yet is embedded: compiled by the old path where it stands);
//! `MIMIC_IR=0` turns it off (the old path for everything), and
//! `MIMIC_IR=print` also prints each function's IR.

use crate::{Cg, OrStr, R, SPEC_LOADS, SPEC_OPS, V};
use inkwell::values::{BasicValueEnum, IntValue, PointerValue};
use mimic_check::types::{El, Ty};
use mimic_ir::{Function, Op, Region};
use mimic_syntax::ast::RoutePart;

/// A list of i64 kept in registers: its data's pointer, length and room.
type RegList<'ctx> = (PointerValue<'ctx>, IntValue<'ctx>, IntValue<'ctx>);

/// Whether a field read at every step of a loop from a record made before
/// it is read once before the loop (`MIMIC_LOOP_FIELDS=0`: at each step,
/// to compare).
fn loop_fields() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("MIMIC_LOOP_FIELDS").as_deref() != Ok("0"))
}

/// Whether `MIMIC_IR` asks for the IR (read once).
pub(crate) fn wanted() -> (bool, bool) {
    static MODE: std::sync::OnceLock<(bool, bool)> = std::sync::OnceLock::new();
    *MODE.get_or_init(|| match std::env::var("MIMIC_IR").as_deref() {
        Ok("print") => (true, true),
        Ok("0") => (false, false),
        _ => (true, false),
    })
}

/// Whether value `v` is read only by expressions left to the old path
/// (and let go): records stored flat need no other reader (fuse.rs).
fn only_embedded(r: &Region, v: mimic_ir::Val) -> bool {
    r.result != Some(v)
        && r.insts.iter().all(|i| match &i.op {
            // (each expression reading it only as what a `¨` goes over:
            // read any other way, a list of records would be made there)
            Op::Embed { expr, uses, .. } => uses.iter().filter(|(_, u, _)| *u == v).all(|(n, ..)| {
                // SAFETY: the syntax tree outlives the compile
                let e: &mimic_syntax::ast::Expr = unsafe { &**expr };
                let (mut all, mut each) = (0usize, 0usize);
                e.walk(&mut |x| match &x.kind {
                    mimic_syntax::ast::ExprKind::Path(p) if p.len() == 1 && p[0] == *n => all += 1,
                    mimic_syntax::ast::ExprKind::Prim { prim: mimic_syntax::glyphs::Prim::Each, args } if matches!(args.first().map(|a| &a.kind), Some(mimic_syntax::ast::ExprKind::Path(p)) if p.len() == 1 && p[0] == *n) => each += 1,
                    _ => {}
                });
                all == each
            }),
            Op::Drop(_) => true,
            op => !op.operands().contains(&v) && op.regions().iter().all(|g| only_embedded(g, v)),
        })
}

/// Whether the region (or one inside it) takes parameter `n` over, clearing
/// its slot.
fn takes(r: &Region, n: u32) -> bool {
    r.insts.iter().any(|i| matches!(i.op, Op::Take(m) if m == n) || i.op.regions().into_iter().any(|g| takes(g, n)))
}

impl Cg<'_, '_> {
    /// How a conversion of the embedded expression `e` names it when it
    /// fails: `` `let q` `` where `e` is the value of a `let` with a declared
    /// type (as the old path's `let` names it), else "value".
    fn let_named(&self, e: &mimic_syntax::ast::Expr) -> String {
        use mimic_syntax::ast::{Block, ExprKind, Stmt};
        fn scan(b: &Block, e: &mimic_syntax::ast::Expr, out: &mut Option<String>) {
            for st in &b.stmts {
                if let Stmt::Let { name, ty: Some(_), value, .. } = st
                    && std::ptr::eq(value, e)
                {
                    *out = Some(name.clone());
                }
            }
        }
        let mut out = None;
        if let Some(k) = self.cur_fid
            && let mimic_check::FnKind::User(d) = &self.p.fns[k].kind
        {
            scan(&d.body, e, &mut out);
            d.body.walk(&mut |x| {
                if let ExprKind::Block(b) | ExprKind::Unsafe(b) | ExprKind::If { then: b, .. } = &x.kind {
                    scan(b, e, &mut out);
                }
            });
        }
        out.map(|n| format!("`let {n}`")).unwrap_or_else(|| "value".into())
    }
}

impl<'ctx> Cg<'ctx, '_> {
    /// The lazy lets an embedded expression reads, as the old path holds
    /// them: one it fuses where it is read (an array expression) a lazy
    /// let; any other (a `let` computed only on the right of an `and` /
    /// `or`, the IR's `sink_lazy`) computed where it is read, as the old
    /// path's own such lets (`sunk`).
    pub(crate) fn install_lazies(&mut self, lazies: &[(String, *const mimic_syntax::ast::Expr)]) {
        for (name, e) in lazies {
            // SAFETY: the syntax tree outlives the compile
            if self.is_fae(unsafe { &**e }) {
                self.lazies.push((name.clone(), *e));
            } else {
                self.sunk.push((name.clone(), *e));
            }
        }
    }
}

/// The regions whose result is the function's: its body, and the branches
/// of an `if` that is the result of one of these (each branch of a `match`
/// lowered as `if`s). In the version giving a tuple as parts, a tuple made
/// there is given as its parts.
fn tail_regions(f: &Function) -> Vec<*const Region> {
    fn walk(r: &Region, out: &mut Vec<*const Region>) {
        out.push(r as *const Region);
        let Some(v) = r.result else { return };
        if let Some(Op::If { then, els, .. }) = r.insts.iter().find(|i| i.dst == v).map(|i| &i.op) {
            walk(then, out);
            walk(els, out);
        }
    }
    let mut out = Vec::new();
    walk(&f.body, &mut out);
    out
}

/// A region that only yields a truth value written in the program.
fn const_bool(r: &Region) -> Option<bool> {
    match (r.insts.as_slice(), r.result) {
        ([i], Some(v)) if i.dst == v => match i.op {
            Op::Bool(b) => Some(b),
            _ => None,
        },
        _ => None,
    }
}

/// What the IR's lowering asks: the old path's own answers, in a scope
/// holding the IR's variables (read only for their types and mutability).
impl mimic_ir::Hints for Cg<'_, '_> {
    fn verify_byte(&mut self, e: &mimic_syntax::ast::Expr) -> bool {
        self.vo_bytes.contains(&mimic_check::types::id(e))
    }
    fn lazy(&mut self, name: &str, value: &mimic_syntax::ast::Expr, rest: &[mimic_syntax::ast::Stmt], tail: Option<&mimic_syntax::ast::Expr>, scope: &[(String, mimic_ir::Ty)], lazies: &[(String, *const mimic_syntax::ast::Expr)]) -> bool {
        let null = self.ptr.const_null();
        let locals = scope.iter().map(|(n, t)| crate::Local { name: n.clone(), slot: null, ty: checker_ty(*t), owned: false, mutable: false, moves: false, range: None }).collect();
        self.scopes.push(locals);
        let mark = self.lazies.len();
        self.lazies.extend(lazies.iter().cloned());
        let lazy = self.lazy_candidate(name, value, rest, tail);
        self.lazies.truncate(mark);
        self.scopes.pop();
        lazy
    }

    fn view_lets_of(&mut self, b: &mimic_syntax::ast::Block) -> Vec<usize> {
        let saved = std::mem::take(&mut self.view_let_ids);
        self.view_lets(b);
        let ids: Vec<usize> = self.view_let_ids.iter().copied().collect();
        self.view_let_ids = saved;
        ids
    }

    fn view_made(&mut self, e: &mimic_syntax::ast::Expr) -> bool {
        let Some(sp) = self.cur_spec.clone() else { return false };
        self.view_made_in(&sp, e)
    }

    fn view_chain(&mut self, e: &mimic_syntax::ast::Expr) -> bool {
        let Some(sp) = self.cur_spec.clone() else { return false };
        self.view_chain_in(&sp, e)
    }

    fn text_views(&mut self, body: &mimic_syntax::ast::Block) -> bool {
        let saved = std::mem::take(&mut self.view_let_ids);
        self.view_lets(body);
        let any = !self.view_let_ids.is_empty();
        self.view_let_ids.extend(saved);
        any
    }

    fn sink(&mut self, name: &str, value: &mimic_syntax::ast::Expr, rest: &[mimic_syntax::ast::Stmt], tail: Option<&mimic_syntax::ast::Expr>, scope: &[(String, mimic_ir::Ty)]) -> bool {
        let null = self.ptr.const_null();
        let locals = scope.iter().map(|(n, t)| crate::Local { name: n.clone(), slot: null, ty: checker_ty(*t), owned: false, mutable: false, moves: false, range: None }).collect();
        self.scopes.push(locals);
        let sink = self.sink_candidate(name, value, rest, tail);
        self.scopes.pop();
        sink
    }

    fn fusible(&mut self, e: &mimic_syntax::ast::Expr, scope: &[(String, mimic_ir::Ty)], lazies: &[(String, *const mimic_syntax::ast::Expr)]) -> bool {
        let null = self.ptr.const_null();
        let locals = scope.iter().map(|(n, t)| crate::Local { name: n.clone(), slot: null, ty: checker_ty(*t), owned: false, mutable: false, moves: false, range: None }).collect();
        self.scopes.push(locals);
        let mark = self.lazies.len();
        self.lazies.extend(lazies.iter().cloned());
        let ok = self.is_fae(e);
        self.lazies.truncate(mark);
        self.scopes.pop();
        ok
    }

    fn spec(&mut self, key: &crate::types::Key) -> Option<std::rc::Rc<crate::types::Spec>> {
        Cg::spec(self, key).ok()
    }

    fn takes(&mut self, key: &crate::types::Key) -> Vec<bool> {
        self.consumed(key)
    }

    fn byte_views(&mut self, key: &crate::types::Key) -> Vec<bool> {
        self.byte_views_of(key)
    }

    fn reg_record(&mut self, tid: usize) -> bool {
        // (asked while lowering, before a function is being compiled:
        // in_place_ok's check of the target without one)
        !self.module.get_triple().as_str().to_string_lossy().starts_with("bpf") && self.reg_fields(tid).is_some()
    }

    fn runs_apart(&mut self, stmts: &[mimic_syntax::ast::Stmt]) -> bool {
        Cg::runs_apart(self, stmts)
    }

    fn starts_task(&mut self, stmts: &[mimic_syntax::ast::Stmt]) -> bool {
        Cg::starts_task(self, stmts)
    }

    fn fork_run(&mut self, stmts: &[mimic_syntax::ast::Stmt]) -> Vec<*const mimic_syntax::ast::Expr> {
        // (where `fork_lets` would fork them: the function being defined)
        if self.cur_fn.is_none() || self.cur_fn != self.fj_site() {
            return Vec::new();
        }
        let run = Cg::fork_run(self, stmts);
        if run.len() >= 2 { run } else { Vec::new() }
    }

    fn enter(&mut self, at: Option<(mimic_check::FnId, std::rc::Rc<crate::types::Spec>)>) {
        match at {
            Some((f, spec)) => {
                self.hint_saved.push((self.cur_spec.replace(spec), self.cur_mod, self.cur_fid));
                self.cur_mod = self.p.fns[f].module;
                self.cur_fid = Some(f);
            }
            None => {
                if let Some((spec, m, f)) = self.hint_saved.pop() {
                    (self.cur_spec, self.cur_mod, self.cur_fid) = (spec, m, f);
                }
            }
        }
    }

    fn pure_fn(&mut self, f: mimic_check::FnId) -> bool {
        // (a function calling one of its parameters is as pure as what it
        // is given, which is checked where it is called, not here: what it
        // does with a list is unknown)
        self.purity.fns.get(f).copied().unwrap_or(false) && !self.purity.fn_params.get(f).is_some_and(|ps| ps.iter().any(|x| *x))
    }

    fn in_cycle(&mut self, f: mimic_check::FnId) -> bool {
        if self.cycles.is_none() {
            self.cycles = Some(cycles(self.p));
        }
        self.cycles.as_ref().and_then(|c| c.get(f).copied()).unwrap_or(true)
    }

    fn pure_expr(&mut self, at: mimic_check::FnId, spec: &std::rc::Rc<crate::types::Spec>, e: &mimic_syntax::ast::Expr) -> bool {
        // (`¨` building a screen's rows keeps its function, and what that
        // captures, for the next frame: mim_each_memo. A function value not
        // known when compiling, a parameter or a closure held in a
        // variable, may do anything with a list: its purity is checked
        // where it is made, not what it keeps)
        use mimic_syntax::ast::ExprKind;
        let module = self.p.fns[at].module;
        let mut bad = false;
        e.walk(&mut |x| match &x.kind {
            ExprKind::Prim { prim: mimic_syntax::glyphs::Prim::Each, .. } => {
                bad |= spec.exprs.get(&mimic_check::types::id(x)).is_none_or(|t| self.screen_rows(*t));
            }
            ExprKind::Path(path) => match self.p.lookup(module, path) {
                Some(mimic_check::Resolved::Fn(g)) => bad |= self.purity.fn_params.get(g).is_some_and(|ps| ps.iter().any(|x| *x)),
                Some(_) => {}
                None => bad |= spec.exprs.get(&mimic_check::types::id(x)).is_none_or(|t| *t == Ty::Dyn),
            },
            ExprKind::Call { callee, .. } => bad |= !matches!(callee.kind, ExprKind::Path(_) | ExprKind::Lambda { .. }),
            _ => {}
        });
        !bad && self.purity.expr_is_pure(self.p, module, Some(at), e)
    }

    fn lends(&mut self, _at: mimic_check::FnId, spec: &std::rc::Rc<crate::types::Spec>, site: usize, i: usize) -> bool {
        self.lends_at(spec, site, i)
    }

    fn ret_block(&mut self, _at: mimic_check::FnId, spec: &std::rc::Rc<crate::types::Spec>, site: usize) -> Option<u64> {
        self.ret_block_at(spec, site)
    }

    fn stack_budget(&mut self) -> u64 {
        // (asked while lowering, before the function is being compiled)
        self.stack_budget_bytes()
    }
}

pub(crate) fn checker_ty(t: mimic_ir::Ty) -> Ty {
    match t {
        mimic_ir::Ty::Unit => Ty::Unit,
        mimic_ir::Ty::I64 => Ty::I64,
        mimic_ir::Ty::F64 => Ty::F64,
        mimic_ir::Ty::Bool => Ty::Bool,
        mimic_ir::Ty::Int(k) => Ty::int(k),
        mimic_ir::Ty::F32 => Ty::F32,
        mimic_ir::Ty::Cplx(c64) => if c64 { Ty::C64 } else { Ty::C128 },
        mimic_ir::Ty::Agg(t) | mimic_ir::Ty::List(t) | mimic_ir::Ty::Rec(t) | mimic_ir::Ty::Parts(t) => t,
        // (a text view: its bytes and length, read as a text)
        mimic_ir::Ty::View => Ty::Arr(El::Char, 0),
    }
}

/// What is known of the IR loops being compiled (see Cg::loop_ranges and
/// Cg::loop_check).
#[derive(Default)]
pub(crate) struct LoopFacts<'ctx> {
    /// the ranges of a tuple's parts made in registers, by value, without
    /// what calls give parameters (as `ir_ranges0`)
    tuples0: std::collections::HashMap<u32, Vec<Option<crate::range::Range>>>,
    /// a loop state's part (the state's value, the part): its range
    /// wherever it is read
    parts: std::collections::HashMap<(u32, u32), crate::range::Range>,
    /// narrower in the step: a counter stops before it is read there
    /// (`settle(s => … xs[s.0] …, s => s.0 == n)`); `u32::MAX` the state
    /// itself, a number
    in_step: std::collections::HashMap<(u32, u32), crate::range::Range>,
    /// the loops being compiled, the innermost last
    open: Vec<OpenLoop<'ctx>>,
    /// lists of a loop's state of parts only it holds while it runs
    /// (mimic_ir::parts_held_lists): changed with no question of who
    /// else holds them
    held: std::collections::HashSet<u32>,
    /// a list's length read in the function: the length's value, the list's
    lens: std::collections::HashMap<u32, u32>,
    /// a loop state's part (the state's value, the part) that starts at 0
    /// or above, only grows, and is below a list's length in the step (a
    /// `for` that can `break` or `return`, `… else { not (s.k < ≢ xs) }`):
    /// that list's value
    below: std::collections::HashMap<(u32, u32), u32>,
    /// the values reading such a part in the step: the list's value
    below_vals: std::collections::HashMap<u32, u32>,
}

/// An IR loop being compiled: the block before it, the values made inside
/// it, and the checks of a list made before it already made in that block
/// (by the list's value and kind: the largest index checked, its result).
pub(crate) struct OpenLoop<'ctx> {
    pre: inkwell::basic_block::BasicBlock<'ctx>,
    inside: std::collections::HashSet<u32>,
    checks: std::collections::HashMap<(u32, u64), (i64, IntValue<'ctx>)>,
    /// a counted loop (a `for` over a range, `evolve` n steps): its count
    /// (made before it) and the values that are its index plus a number
    /// made before it (the index itself: `None`), `i` of `for i in lo ‥ hi`
    counted: Option<(mimic_ir::Val, Vec<(mimic_ir::Val, Option<mimic_ir::Val>)>)>,
    /// checks of a list made before the loop against its count, made in
    /// the block before it (by the list's value, its kind and the index)
    count_checks: std::collections::HashMap<(u32, u64, u32), IntValue<'ctx>>,
    /// a loop keeping its list in registers, or lists of its state of
    /// parts only it holds: each list's values in its step (the state and
    /// each list a change of it makes), its length when the loop starts
    /// (which the step can only make larger) and the block that length is
    /// known at the end of
    reg: Vec<(std::collections::HashSet<u32>, IntValue<'ctx>, inkwell::basic_block::BasicBlock<'ctx>)>,
    /// the header (kind word and length) of a list made before the loop
    /// and only read in it, loaded in the block before it (by the list's
    /// value): a step reads no header of it
    hdrs: std::collections::HashMap<u32, (IntValue<'ctx>, IntValue<'ctx>)>,
    /// the values made at every step: those of the step's (and `done`'s)
    /// own instructions, not of an `if` or a loop inside it
    always: std::collections::HashSet<u32>,
    /// the state keeps a list in registers as an array (vm's stack): no
    /// header read before the loop (see [`Cg::loop_hdr`])
    arrays: bool,
    /// the step (or `done`) grows a list, `push` or `concat`: a call when
    /// the list has no room left, which LLVM must assume writes any memory
    grows: bool,
}

/// A record a loop keeps as loop variables (see
/// mimic_ir::record_in_registers): the record itself, held once by the
/// loop, its slots for lists emptied (it is only put back together when the
/// loop ends), and each field's value.
#[derive(Clone)]
pub(crate) struct RegRec<'ctx> {
    shell: PointerValue<'ctx>,
    tid: usize,
    fields: Vec<RegField<'ctx>>,
}

/// A field of a [`RegRec`]: a number (stored raw in the record), or a list
/// of i64 kept in registers as [`Cg::reg_lists`]'s are.
#[derive(Clone, Copy)]
pub(crate) enum RegField<'ctx> {
    Num(BasicValueEnum<'ctx>, Ty),
    List(PointerValue<'ctx>, IntValue<'ctx>, IntValue<'ctx>),
}

/// What a field of a record kept in registers is (see [`Cg::reg_fields`]).
#[derive(Clone, Copy)]
pub(crate) enum RegKind {
    Num(El, Ty),
    List,
}

/// A row of a list of lists changed where the list keeps it
/// (`mimic_ir::row_changes`). At the change: the list, the index, and the
/// put back (`From`); at the put back: the list the change already gave
/// (`Back`); at the change's drop: nothing to do, the list holds it
/// (`Kept`).
#[derive(Clone, Copy)]
pub(crate) enum RowCh<'ctx> {
    From(mimic_ir::Val, mimic_ir::Val, mimic_ir::Val),
    Back(V<'ctx>),
    Kept,
}

/// One change of a list of i64, its numbers computed.
#[derive(Clone)]
enum Ch<'ctx> {
    Put(IntValue<'ctx>, IntValue<'ctx>),
    Push(IntValue<'ctx>),
    /// put and push on a list of bytes (the number checked to be one)
    PutU8(IntValue<'ctx>, IntValue<'ctx>),
    PushU8(IntValue<'ctx>),
    /// put and push on a list of f64
    PutF64(IntValue<'ctx>, inkwell::values::FloatValue<'ctx>),
    PushF64(inkwell::values::FloatValue<'ctx>),
    /// appends a list of i64 (lent), or of bytes onto bytes (`true`: the
    /// code generator's lists proven bytes)
    Concat(PointerValue<'ctx>, bool),
    /// appends these numbers (a short list of i64 kept in registers: no
    /// list made for it)
    Append(Vec<IntValue<'ctx>>),
    /// appends `n` copies of a number
    Fill(IntValue<'ctx>, IntValue<'ctx>),
    /// appends the first `n` of these numbers (a short list kept in
    /// registers whose length is known only when running)
    Short(Vec<IntValue<'ctx>>, IntValue<'ctx>),
    /// appends the first `n` of these numbers (all of them: None) to a list
    /// of bytes, each one a byte (else the runtime stops the program)
    AppendU8(Vec<IntValue<'ctx>>, Option<IntValue<'ctx>>),
}

impl<'ctx> Cg<'ctx, '_> {
    /// The body of the function being defined, from its IR: the value it
    /// gives (its parameters are in their slots already).
    /// The range of the number `op` makes, when known (see range.rs): of
    /// constants, operators on numbers whose ranges are known, and calls of
    /// functions of numbers.
    ///
    /// `params`: with what every call gives the function's parameters
    /// (elems.rs); without, the ranges a bounds check relies on (a check
    /// made once from a parameter's range is not hoisted out of the loop a
    /// function calling itself becomes: `segments` +73%).
    fn ir_range(&self, op: &Op, params: bool) -> Option<crate::range::Range> {
        let map = if params { &self.ir_ranges } else { &self.ir_ranges0 };
        let get = |v: &mimic_ir::Val| map.get(&v.0).copied();
        match op {
            Op::Int(n) => Some((*n, *n)),
            // a loop state's part whose range is known (loop_ranges)
            Op::Get(v, k) if self.ir_loops.parts.contains_key(&(v.0, *k)) => self.ir_loops.parts.get(&(v.0, *k)).copied(),
            // a parameter: what every call gives it (elems.rs)
            Op::Param(n) | Op::Take(n) if params => self.elems.get(crate::elems::FKey::Num(self.cur_fid?, *n as usize)),
            Op::Get(v, k) if params => *self.ir_tuples.get(&v.0)?.get(*k as usize)?,
            Op::Bin(o, a, b) => crate::range::binary(*o, get(a), get(b)),
            // an element: the range of the numbers its list holds (elems.rs)
            Op::Index(v, _, _, _) => self.ir_elems.get(&v.0).copied(),
            Op::Un(mimic_syntax::ast::UnOp::Neg, a) => {
                let (lo, hi) = get(a)?;
                Some((hi.checked_neg()?, lo.checked_neg()?))
            }
            // (an argument's range is known only when it is an i64, so none
            // is narrower than the function takes it as)
            Op::Call { callee, args, .. } => {
                let rs: Vec<Option<crate::range::Range>> = args.iter().map(get).collect();
                self.call_range(*callee, &rs, crate::range::DEPTH)
            }
            _ => None,
        }
    }

    /// `(x << r | x >>> (32 - r)) & 0xFFFFFFFF` with `x` in 0 … 2³² - 1
    /// and `r` in 1 … 31: the 32 bits rotated left by `r`.
    fn rotl32(&self, x: IntValue<'ctx>, r: IntValue<'ctx>) -> R<IntValue<'ctx>> {
        let (i32t, i64t) = (self.ctx.i32_type(), self.ctx.i64_type());
        let b = &self.b;
        let lo = b.build_int_truncate(x, i32t, "").s()?;
        let r32 = b.build_int_truncate(r, i32t, "").s()?;
        let fshl = inkwell::intrinsics::Intrinsic::find("llvm.fshl").ok_or("no llvm.fshl")?.get_declaration(&self.module, &[i32t.into()]).ok_or("no llvm.fshl")?;
        let rot = b.build_call(fshl, &[lo.into(), lo.into(), r32.into()], "").s()?.try_as_basic_value().basic().unwrap().into_int_value();
        b.build_int_z_extend(rot, i64t, "").s()
    }

    /// The range of the numbers a list `op` gives holds, when known: a
    /// parameter's, a record field's, a function's result (elems.rs).
    fn ir_elems_of(&self, op: &Op) -> Option<crate::range::Range> {
        use crate::elems::FKey;
        match op {
            Op::Param(n) | Op::Take(n) => self.elems.get(FKey::Param(self.cur_fid?, *n as usize)),
            // a part of a tuple made here
            Op::Get(v, k) => self.ir_tuple_elems.get(&v.0)?.get(*k as usize).copied().flatten(),
            // (a tuple's part: nothing known)
            Op::Field { tid, var, .. } if *tid == usize::MAX || var.is_some() => None,
            Op::Field { tid, k, .. } => self.elems.get(FKey::Field(mimic_check::types::obj_tid(*tid as u32) as u32, *k as usize)),
            Op::Call { callee, .. } => self.elems.get(FKey::Ret(*callee)),
            // a map: the range of what it computes for each element
            Op::Map(t) => self.tree_range(t),
            // a literal of numbers written out
            // SAFETY: the syntax tree outlives the compile
            Op::Embed { expr, .. } => crate::range::const_list(unsafe { &**expr }).map(|xs| (xs.iter().copied().min().unwrap_or(0), xs.iter().copied().max().unwrap_or(0))),
            _ => None,
        }
    }

    /// The range of every element a map's tree computes, when known: of
    /// numbers, indices (`⍳ n`), elements of lists whose numbers' range is
    /// known, and operators on them; a map the old path builds, `⍳ n ¨ (i
    /// => …)`, by its function's body, `i` in 0 … n - 1.
    pub(crate) fn tree_range(&self, t: &mimic_ir::Tree) -> Option<crate::range::Range> {
        use mimic_ir::Tree;
        use mimic_syntax::ast::ExprKind;
        let r0 = |v: &mimic_ir::Val| self.ir_ranges0.get(&v.0).copied();
        match t {
            Tree::Int(n) => Some((*n, *n)),
            Tree::Scalar(v) => r0(v),
            Tree::Iota(n) => r0(n).filter(|r| r.1 >= 1).map(|(_, hi)| (0, hi - 1)),
            Tree::Leaf(v, El::I64) => self.ir_elems.get(&v.0).copied(),
            // (a byte: 0 … 255)
            Tree::Leaf(_, El::U8) => Some((0, 255)),
            Tree::Bin(op, a, b) => crate::range::binary(*op, self.tree_range(a), self.tree_range(b)),
            Tree::Un(mimic_syntax::ast::UnOp::Neg, a) => {
                let (lo, hi) = self.tree_range(a)?;
                Some((hi.checked_neg()?, lo.checked_neg()?))
            }
            Tree::Ast { expr, uses, .. } => {
                // SAFETY: the syntax tree outlives the compile
                let e: &mimic_syntax::ast::Expr = unsafe { &**expr };
                let ExprKind::Prim { prim: mimic_syntax::glyphs::Prim::Each, args } = &e.kind else { return None };
                let ExprKind::Lambda { params, body } = &args.get(1)?.kind else { return None };
                if params.len() != 1 {
                    return None;
                }
                // the index's range, when the map is over `⍳ n`
                let count = match &args[0].kind {
                    ExprKind::Prim { prim: mimic_syntax::glyphs::Prim::Iota, args: ia } if ia.len() == 1 => match &ia[0].kind {
                        ExprKind::Int(n) => Some((*n, *n)),
                        ExprKind::Path(p) if p.len() == 1 => uses.iter().find(|(n, ..)| *n == p[0]).and_then(|(_, v, _)| r0(v)),
                        _ => None,
                    },
                    _ => None,
                };
                let at = count.filter(|r| r.1 >= 1).map(|(_, hi)| (0, hi - 1));
                // (over bytes: each 0 … 255)
                let at = at.or_else(|| matches!(self.ty_of(&args[0]), Ty::Arr(El::U8, _)).then_some((0, 255)));
                // the IR's numbers and lists it reads, with what is known of
                // them, where the body binds none of their names again
                let names: Vec<&str> = uses.iter().map(|(n, ..)| n.as_str()).filter(|n| *n != params[0]).collect();
                let keeps = match &body.kind {
                    ExprKind::Block(b) => crate::block_keeps(b, &names),
                    _ => {
                        let mut plain = true;
                        body.walk(&mut |x| plain &= !matches!(x.kind, ExprKind::Lambda { .. } | ExprKind::Block(_) | ExprKind::Match { .. }));
                        plain
                    }
                };
                let mut env = vec![(params[0].clone(), at)];
                let mut lists = Vec::new();
                if keeps {
                    for (n, v, t) in uses {
                        if *n == params[0] {
                            continue;
                        }
                        match t {
                            mimic_ir::Ty::I64 => env.insert(0, (n.clone(), r0(v))),
                            mimic_ir::Ty::List(Ty::Arr(El::I64, _)) => {
                                if let Some(r) = self.ir_elems.get(&v.0) {
                                    lists.push((n.clone(), *r));
                                }
                            }
                            _ => {}
                        }
                    }
                }
                let mark = self.ast_elems.borrow().len();
                self.ast_elems.borrow_mut().extend(lists);
                let r = self.range_in(body, &env, crate::range::DEPTH);
                self.ast_elems.borrow_mut().truncate(mark);
                r
            }
            _ => None,
        }
    }

    /// The name a tree's syntax reads a chars value under (chars.rs
    /// ir_dual_vals) and that value: None when it reads none.
    fn ir_dual_of(&self, t: &mimic_ir::Tree, vals: &[Option<V<'ctx>>]) -> R<Option<(String, PointerValue<'ctx>)>> {
        let mut asts = Vec::new();
        crate::chars::tree_asts(t, &mut asts);
        for (_, uses, _) in asts {
            if let Some((n, v, _)) = uses.iter().find(|(_, v, _)| self.ir_dual.contains(&v.0)) {
                let Some(Some(V::P(p, _))) = vals.get(v.0 as usize) else { return Err("internal compiler error: chars value".into()) };
                return Ok(Some((n.clone(), *p)));
            }
        }
        Ok(None)
    }

    /// `make` run twice, for chars value `at` read as `name` being its text
    /// (all ASCII) and being its list: the value of the one run.
    fn ir_twice(&mut self, name: &str, at: PointerValue<'ctx>, ty: Ty, make: &mut dyn FnMut(&mut Self) -> R<V<'ctx>>) -> R<V<'ctx>> {
        let text = self.is_text_ptr(at)?;
        let f = self.cur_fn.ok_or("internal compiler error: no function")?;
        let (vb, lb, merge) = (self.ctx.append_basic_block(f, "chars_text"), self.ctx.append_basic_block(f, "chars_list"), self.ctx.append_basic_block(f, "chars_done"));
        self.b.build_conditional_branch(text, vb, lb).s()?;
        let saved = self.dual.clone();
        let mut incoming = Vec::new();
        for (bb, mode) in [(vb, crate::chars::Dual::View), (lb, crate::chars::Dual::List)] {
            self.b.position_at_end(bb);
            self.dual = Some((name.to_string(), mode));
            let v = make(self);
            self.dual = saved.clone();
            let v = self.as_ty(v?, ty, "value")?;
            let v = self.own(v)?;
            incoming.push((self.basic(v), self.b.get_insert_block().unwrap()));
            self.b.build_unconditional_branch(merge).s()?;
        }
        self.b.position_at_end(merge);
        let phi = self.b.build_phi(self.repr(ty), "chars_v").s()?;
        for (v, bb) in &incoming {
            phi.add_incoming(&[(v, *bb)]);
        }
        Ok(self.val_of(phi.as_basic_value(), ty, true))
    }

    pub(crate) fn ir_body(&mut self, f: &Function) -> R<V<'ctx>> {
        // (IR values are numbered afresh in each function: what is known of
        // them is the function's own)
        let saved = (std::mem::take(&mut self.ir_ranges), std::mem::take(&mut self.ir_tuples), std::mem::take(&mut self.ir_elems), std::mem::take(&mut self.ir_ranges0), std::mem::take(&mut self.ir_chars));
        let saved_consts = std::mem::take(&mut self.ir_consts);
        let saved_tuple_elems = std::mem::take(&mut self.ir_tuple_elems);
        let saved_recs = std::mem::take(&mut self.ir_recs);
        let saved_rows = std::mem::take(&mut self.ir_rows);
        let saved_dual = (std::mem::take(&mut self.ir_dual), self.dual.take());
        self.ir_dual = self.ir_dual_vals(f);
        let saved_regs = (std::mem::take(&mut self.reg_lists), std::mem::take(&mut self.regs_vals), self.regs_param.take());
        let saved_unmade = (std::mem::take(&mut self.ir_seeds), std::mem::take(&mut self.ir_unmade));
        let saved_inl = std::mem::replace(&mut self.ir_inlined, f.inlined.clone());
        let saved_loops = std::mem::take(&mut self.ir_loops);
        // a list parameter kept in registers through calls of itself (regs.rs)
        let r = (|| {
            self.regs_param = self.cur_key.clone().filter(|_| self.bview_mode.is_none()).and_then(|k| self.regs_choose(f, &k));
            if let Some(n) = self.regs_mode
                && self.regs_param != Some(n)
            {
                // (a version handed the list in registers that cannot keep
                // it so after all: the length written back first)
                if let Some((len, _)) = self.regs_in.take() {
                    let p = self.cur_fn.ok_or("internal compiler error: no function")?.get_nth_param(n as u32).ok_or("internal compiler error: no parameter")?.into_pointer_value();
                    self.reg_sync(p, len)?;
                }
                self.regs_param = None;
            }
            self.ir_body_in(f)
        })();
        (self.reg_lists, self.regs_vals, self.regs_param) = saved_regs;
        (self.ir_seeds, self.ir_unmade) = saved_unmade;
        self.ir_inlined = saved_inl;
        self.ir_loops = saved_loops;
        (self.ir_ranges, self.ir_tuples, self.ir_elems, self.ir_ranges0, self.ir_chars) = saved;
        self.ir_tuple_elems = saved_tuple_elems;
        self.ir_recs = saved_recs;
        self.ir_rows = saved_rows;
        self.ir_consts = saved_consts;
        (self.ir_dual, self.dual) = saved_dual;
        r
    }

    fn ir_body_in(&mut self, f: &Function) -> R<V<'ctx>> {
        // (the counts read: of this function's values, numbered its own way)
        let outer = std::mem::take(&mut self.rc_once);
        let r = self.ir_body_at(f);
        self.rc_once = outer;
        r
    }

    fn ir_body_at(&mut self, f: &Function) -> R<V<'ctx>> {
        let mut vals: Vec<Option<V<'ctx>>> = vec![None; f.values as usize];
        if self.body_exit.is_some() {
            // `main` runs once and the process exits after it, so its own
            // values are not freed one by one (see Cg::exit_fid); the old
            // path keeps a `let` until the end of its scope too, so this
            // holds no more memory than it would. Drops inside loops and
            // branches stay.
            // (the branches of an `if` that ends the body too, `let x = f()
            // else { return }`'s rest: what follows runs once, then the exit)
            fn strip(r: &mut Region, out: &mut Vec<usize>) {
                r.insts.retain(|i| !matches!(i.op, Op::Drop(_)));
                out.push(r as *const Region as usize);
                let Some(v) = r.result else { return };
                if let Some(Op::If { then, els, .. }) = r.insts.iter_mut().find(|i| i.dst == v).map(|i| &mut i.op) {
                    strip(then, out);
                    strip(els, out);
                }
            }
            let mut body = f.body.clone();
            let mut tops = Vec::new();
            strip(&mut body, &mut tops);
            self.ir_exit_top = tops;
            let r = self.ir_region(f, &body, &mut vals);
            self.ir_exit_top = Vec::new();
            return r;
        }
        self.ir_region(f, &f.body, &mut vals)
    }

    pub(crate) fn ir_region(&mut self, f: &Function, r: &Region, vals: &mut Vec<Option<V<'ctx>>>) -> R<V<'ctx>> {
        let rows = if self.in_place_ok() { mimic_ir::row_changes(r) } else { Vec::new() };
        for &(b, d) in &rows {
            if let Some(Op::Put { list, index, .. }) = r.insts.iter().find(|i| i.dst == d).map(|i| &i.op) {
                self.ir_rows.insert(b.0, RowCh::From(*list, *index, d));
            }
        }
        // (a count read in this region is not seen after it: the region's
        // code need not run before what follows)
        let saved = self.rc_once.clone();
        let kinded = self.ir_kinded.len();
        for i in &r.insts {
            if let Err(e) = self.ir_one(f, r, i, vals) {
                self.ir_kinded.truncate(kinded);
                return Err(e);
            }
        }
        self.ir_kinded.truncate(kinded);
        self.rc_once.retain(|e| saved.contains(e));
        // (the region's own, all used by now)
        for (b, d) in rows {
            self.ir_rows.remove(&b.0);
            self.ir_rows.remove(&d.0);
        }
        // a list kept in registers through calls, leaving: its length
        // written back into its header
        if let Some(v) = r.result
            && self.regs_vals.contains(&v.0)
            && let Some(&(p, len, _)) = self.reg_lists.get(&v.0)
        {
            self.reg_sync(p, len)?;
        }
        self.ir_region_end(r, vals)
    }

    /// One instruction of region `r`, its value stored.
    pub(crate) fn ir_one(&mut self, f: &Function, r: &Region, i: &mimic_ir::Inst, vals: &mut Vec<Option<V<'ctx>>>) -> R<()> {
        // (a value read whole, not a field read or a moved `with`'s base:
        // its count may change, see `rc_once`)
        let ops = match &i.op {
            Op::Field { .. } => Vec::new(),
            Op::With { base, moved: true, .. } => i.op.operands().into_iter().filter(|v| v != base).collect(),
            op => op.operands(),
        };
        self.rc_once.retain(|(v, _)| !ops.contains(&mimic_ir::Val(*v)));
        // (a loop's regions run again: no test from before it holds there)
        if matches!(i.op, Op::Loop { .. }) {
            let before = std::mem::take(&mut self.rc_once);
            let x = self.ir_one_in(f, r, i, vals);
            self.rc_once = before;
            return x;
        }
        self.ir_one_in(f, r, i, vals)
    }

    /// [`Cg::ir_one`]'s instruction, compiled.
    fn ir_one_in(&mut self, f: &Function, r: &Region, i: &mimic_ir::Inst, vals: &mut Vec<Option<V<'ctx>>>) -> R<()> {
        {
            self.dbg_at(i.span);
            let ty = checker_ty(i.ty);
            // a call or an embedding in a body inlined here: compiled with
            // that function's types, module and name (see Function::inlined)
            let ctx = match &i.op {
                Op::Call { ctx, .. } | Op::Embed { ctx, .. } if *ctx > 0 => {
                    let (fid, spec) = f.inlined[*ctx as usize - 1].clone();
                    let saved = (self.cur_spec.replace(spec), self.cur_mod, self.cur_fid);
                    self.cur_mod = self.p.fns[fid].module;
                    self.cur_fid = Some(fid);
                    Some(saved)
                }
                _ => None,
            };
            // an embedding reading a record kept in registers: the record
            // put together for it, its lists made held once again after
            // (the expression may have kept one)
            // (one that reads only number fields, `s.run`: those written, no
            // more; the lists stay the loop's alone)
            let mut recs: Vec<u32> = Vec::new();
            if let Op::Embed { expr, uses, .. } = &i.op {
                for (name, v, _) in uses {
                    let Some(rr) = self.reg_recs.get(&v.0).cloned() else { continue };
                    // SAFETY: the syntax tree outlives the compile
                    let e: &mimic_syntax::ast::Expr = unsafe { &**expr };
                    match self.number_fields_read(&rr, name, e) {
                        Some(ks) => {
                            for k in ks {
                                let RegField::Num(x, t) = rr.fields[k] else { continue };
                                let el = self.raw_field(rr.tid, None, k).ok_or("internal compiler error: a field kept in registers not stored raw")?;
                                let fp = self.slot_ptr(rr.shell, k)?;
                                let xv = self.val_of(x, t, false);
                                self.store_raw(fp, xv, el)?;
                            }
                        }
                        None => {
                            self.reg_store(&rr)?;
                            recs.push(v.0);
                        }
                    }
                }
            }
            if let Op::Make(xs) = &i.op {
                let rs = xs.iter().map(|x| self.ir_ranges.get(&x.0).copied()).collect();
                self.ir_tuples.insert(i.dst.0, rs);
                let rs = xs.iter().map(|x| self.ir_ranges0.get(&x.0).copied()).collect();
                self.ir_loops.tuples0.insert(i.dst.0, rs);
                // (and its lists' numbers: `let (pos, v) = (r.pos, r.v)`)
                let es: Vec<Option<crate::range::Range>> = xs.iter().map(|x| self.ir_elems.get(&x.0).copied()).collect();
                if es.iter().any(Option::is_some) {
                    self.ir_tuple_elems.insert(i.dst.0, es);
                }
            }
            if i.ty == mimic_ir::Ty::I64 {
                if let Some(rg) = self.ir_range(&i.op, true) {
                    self.ir_ranges.insert(i.dst.0, rg);
                }
                if let Some(rg) = self.ir_range(&i.op, false) {
                    self.ir_ranges0.insert(i.dst.0, rg);
                }
            }
            if matches!(i.ty, mimic_ir::Ty::List(mimic_check::types::Ty::Arr(El::I64, _))) {
                // (a map of a body inlined in the IR: read with that
                // function's types, as fuse.rs builds it)
                let inl = match &i.op {
                    Op::Map(mimic_ir::Tree::Ast { ctx, .. }) if *ctx != 0 => self.ir_inlined.get(*ctx as usize - 1).cloned(),
                    _ => None,
                };
                let saved = inl.map(|(fid, spec)| (self.cur_spec.replace(spec), self.cur_fid.replace(fid)));
                let rg = self.ir_elems_of(&i.op);
                if let Some((spec, fid)) = saved {
                    self.cur_spec = spec;
                    self.cur_fid = fid;
                }
                if let Some(rg) = rg {
                    self.ir_elems.insert(i.dst.0, rg);
                }
            }
            // (a short list of numbers known when compiling, kept in
            // registers: its numbers, range.rs)
            if let Op::Make(xs) = &i.op
                && matches!(i.ty, mimic_ir::Ty::Agg(mimic_check::types::Ty::Arr(El::I64, _)))
                && !xs.is_empty()
                && let Some(ns) = xs.iter().map(|x| self.ir_ranges0.get(&x.0).copied().filter(|r| r.0 == r.1).map(|r| r.0)).collect::<Option<Vec<i64>>>()
            {
                self.ir_elems.insert(i.dst.0, (*ns.iter().min().unwrap_or(&0), *ns.iter().max().unwrap_or(&0)));
                self.ir_consts.insert(i.dst.0, ns.into());
            }
            // (a literal of numbers written out: its numbers, range.rs)
            if let Op::Embed { expr, .. } = &i.op
                && matches!(i.ty, mimic_ir::Ty::List(mimic_check::types::Ty::Arr(El::I64, _)))
                // SAFETY: the syntax tree outlives the compile
                && let Some(xs) = crate::range::const_list(unsafe { &**expr })
            {
                self.ir_consts.insert(i.dst.0, xs.into());
            }
            let v = self.ir_inst(f, r, i, ty, vals);
            // (a change of a list kept in registers through calls: that list)
            if let Op::Put { list, .. } | Op::Push { list, .. } | Op::Concat { list, .. } = &i.op
                && self.regs_vals.contains(&list.0)
            {
                self.regs_vals.insert(i.dst.0);
            }
            for v in &recs {
                let mut rr = self.reg_recs[v].clone();
                let tid = rr.tid;
                for (k, fl) in rr.fields.iter_mut().enumerate() {
                    if let RegField::List(p, n, room) = *fl {
                        let bytes = self.field_is_bytes(tid, k);
                        *fl = self.reg_bytes_if(bytes, |cg| cg.reg_reown(p, n, room))?;
                    }
                }
                let fp: Vec<(usize, PointerValue<'ctx>)> = rr.fields.iter().enumerate().filter_map(|(k, fl)| if let RegField::List(p, ..) = fl { Some((k, *p)) } else { None }).collect();
                for (k, p) in fp {
                    let sp = self.slot_ptr(rr.shell, k)?;
                    self.b.build_store(sp, p).s()?;
                }
                self.reg_recs.insert(*v, rr);
            }
            if let Some((spec, m, fid)) = ctx {
                (self.cur_spec, self.cur_mod, self.cur_fid) = (spec, m, fid);
            }
            let v = v?;
            vals[i.dst.0 as usize] = Some(v);
        }
        Ok(())
    }

    /// One instruction's value.
    fn ir_inst(&mut self, f: &Function, r: &Region, i: &mimic_ir::Inst, ty: Ty, vals: &mut Vec<Option<V<'ctx>>>) -> R<V<'ctx>> {
        let get = |vals: &Vec<Option<V<'ctx>>>, v: mimic_ir::Val| vals[v.0 as usize].ok_or_else(|| format!("internal compiler error: IR value {v} has no LLVM value"));
        // a row changed where its list keeps it (row_change)
        match (self.ir_rows.get(&i.dst.0).copied(), &i.op) {
            (Some(RowCh::From(l, at, d)), _) => {
                self.ir_rows.remove(&i.dst.0);
                return self.row_change(i, l, at, d, vals);
            }
            (Some(RowCh::Back(v)), _) => {
                self.ir_rows.remove(&i.dst.0);
                return Ok(v);
            }
            (_, Op::Drop(v)) if matches!(self.ir_rows.get(&v.0), Some(RowCh::Kept)) => {
                self.ir_rows.remove(&v.0);
                return Ok(self.null());
            }
            _ => {}
        }
        {
            let v = match &i.op {
                Op::Int(n) if let mimic_ir::Ty::Int(k) = i.ty => V::N(self.int_ty(k).const_int(*n as u64, true), k),
                Op::Int(n) => V::I(self.ctx.i64_type().const_int(*n as u64, true)),
                Op::Float(x) if i.ty == mimic_ir::Ty::F32 => V::F32(self.ctx.f32_type().const_float(*x as f32 as f64)),
                Op::Float(x) => V::F(self.ctx.f64_type().const_float(*x)),
                Op::Bool(b) => V::B(self.ctx.bool_type().const_int(*b as u64, false)),
                // `let x = v else { … }`: whether `v` is `Some`/`Ok`, and its
                // value (a reference of its own; a number unboxed), as the
                // old path does
                Op::IsOk(v) => {
                    let o = self.basic(get(vals, *v)?);
                    let ok = self.call_rt("mim_unwrap_ok", &[o.into()])?.ok_or("internal compiler error: mim_unwrap_ok gave nothing")?.into_int_value();
                    V::B(self.b.build_int_compare(inkwell::IntPredicate::NE, ok, self.ctx.i64_type().const_zero(), "").s()?)
                }
                // a `match` arm's text: its length, then its bytes (inline,
                // as `==` on texts)
                Op::TextIs(v, t) => {
                    let p = self.basic(get(vals, *v)?).into_pointer_value();
                    if t.is_empty() {
                        // (the empty text: its length alone)
                        let i64t = self.ctx.i64_type();
                        let len = self.b.build_load(i64t, self.b.build_struct_gep(self.val_ty(), p, 3, "").s()?, "").s()?.into_int_value();
                        V::B(self.b.build_int_compare(inkwell::IntPredicate::EQ, len, i64t.const_zero(), "").s()?)
                    } else {
                        let lit = self.lit_text(t);
                        V::B(self.text_eq_inline(p, lit)?)
                    }
                }
                // a text pattern with captures: matched by the runtime, as
                // the old path does (`mim_route`)
                // (inline first: the text at least as long as the pattern's
                // texts and one byte a capture, and its first byte the
                // pattern's, so most texts that do not match make no call)
                Op::Route(v, parts) => {
                    let p = self.basic(get(vals, *v)?).into_pointer_value();
                    let (n, kinds, texts, ncap) = self.route_tables(parts);
                    let (i64t, i8t, bool_t) = (self.ctx.i64_type(), self.ctx.i8_type(), self.ctx.bool_type());
                    let min: usize = ncap + parts.iter().map(|x| if let RoutePart::Text(t) = x { t.len() } else { 0 }).sum::<usize>();
                    let first = match parts.first() {
                        Some(RoutePart::Text(t)) => t.as_bytes().first().copied(),
                        _ => None,
                    };
                    let fun = self.cur_fn.ok_or("internal compiler error: a text pattern outside a function")?;
                    let mut no = Vec::new();
                    if min > 0 {
                        let len = self.b.build_load(i64t, self.b.build_struct_gep(self.val_ty(), p, 3, "").s()?, "").s()?.into_int_value();
                        let long = self.b.build_int_compare(inkwell::IntPredicate::SGE, len, i64t.const_int(min as u64, false), "").s()?;
                        let next = self.ctx.append_basic_block(fun, "route_long");
                        no.push(self.b.get_insert_block().unwrap());
                        let done = self.ctx.append_basic_block(fun, "route_done");
                        self.b.build_conditional_branch(long, next, done).s()?;
                        self.b.position_at_end(next);
                        if let Some(c) = first {
                            let one = self.ctx.i32_type().const_int(1, false);
                            let d = unsafe { self.b.build_in_bounds_gep(self.val_ty(), p, &[one], "").s()? };
                            let b0 = self.b.build_load(i8t, d, "").s()?.into_int_value();
                            let same = self.b.build_int_compare(inkwell::IntPredicate::EQ, b0, i8t.const_int(c as u64, false), "").s()?;
                            let call = self.ctx.append_basic_block(fun, "route_call");
                            no.push(self.b.get_insert_block().unwrap());
                            self.b.build_conditional_branch(same, call, done).s()?;
                            self.b.position_at_end(call);
                        }
                        let args = [p.into(), i64t.const_int(n, false).into(), kinds.into(), texts.into(), self.ptr.const_null().into()];
                        let r = self.call_rt("mim_route", &args)?.ok_or("internal compiler error: mim_route gave nothing")?.into_int_value();
                        let m = self.b.build_int_compare(inkwell::IntPredicate::NE, r, i64t.const_zero(), "").s()?;
                        let end = self.b.get_insert_block().unwrap();
                        self.b.build_unconditional_branch(done).s()?;
                        self.b.position_at_end(done);
                        let ph = self.b.build_phi(bool_t, "route").s()?;
                        let f = bool_t.const_zero();
                        for bb in &no {
                            ph.add_incoming(&[(&f, *bb)]);
                        }
                        ph.add_incoming(&[(&m, end)]);
                        V::B(ph.as_basic_value().into_int_value())
                    } else {
                        let args = [p.into(), i64t.const_int(n, false).into(), kinds.into(), texts.into(), self.ptr.const_null().into()];
                        let r = self.call_rt("mim_route", &args)?.ok_or("internal compiler error: mim_route gave nothing")?.into_int_value();
                        V::B(self.b.build_int_compare(inkwell::IntPredicate::NE, r, i64t.const_zero(), "").s()?)
                    }
                }
                // where the captures of a text pattern that matched are:
                // found once, into a block of the function's stack (the
                // value stands for it)
                Op::RouteSpans(v, parts) => {
                    let p = self.basic(get(vals, *v)?);
                    let (n, kinds, texts, ncap) = self.route_tables(parts);
                    let i64t = self.ctx.i64_type();
                    let spans = self.entry_array(i64t.array_type(2 * ncap.max(1) as u32))?;
                    self.call_rt("mim_route_spans", &[p.into(), i64t.const_int(n, false).into(), kinds.into(), texts.into(), spans.into()])?;
                    V::P(spans, false)
                }
                // one capture: its text (owned) or its number
                Op::RouteCap(v, at, k) => {
                    let p = self.basic(get(vals, *v)?);
                    let V::P(spans, _) = get(vals, *at)? else { return Err("internal compiler error: a capture without its spans".into()) };
                    let i64t = self.ctx.i64_type();
                    let args = [p.into(), spans.into(), i64t.const_int(*k as u64, false).into()];
                    match ty {
                        Ty::I64 => V::I(self.call_rt("mim_route_int", &args)?.ok_or("internal compiler error: mim_route_int gave nothing")?.into_int_value()),
                        Ty::F64 => V::F(self.call_rt("mim_route_float", &args)?.ok_or("internal compiler error: mim_route_float gave nothing")?.into_float_value()),
                        _ => self.call_rt_ptr("mim_route_text", &args)?,
                    }
                }
                // which variant a union's value is (read inline)
                Op::Tag(v) => {
                    let b = get(vals, *v)?;
                    V::I(self.obj_tag(b)?)
                }
                // `if has(m, k) { … m[k] … }`: k's entry looked up once
                // (≥ 0, or -1 when missing), and its value read there (as
                // the old path does)
                Op::MapFind { map, key, of } => {
                    let Some(class) = crate::map_key_class(*of) else { return Err("internal compiler error: a lookup in a map of other kinds".into()) };
                    let kv = get(vals, *key)?;
                    let k: inkwell::values::BasicMetadataValueEnum = match class {
                        'i' => self.to_i64(kv)?.into(),
                        'f' => self.to_f64(kv)?.into(),
                        _ => {
                            let b = self.boxed(kv)?;
                            self.basic(b).into()
                        }
                    };
                    let m = self.basic(get(vals, *map)?);
                    V::I(self.call_rt(&format!("mim_map_entry_{class}"), &[m.into(), k])?.ok_or("internal compiler error: mim_map_entry gave nothing")?.into_int_value())
                }
                Op::MapAt { map, entry, of } => {
                    let Some((_, vk)) = crate::map_val_word(*of) else { return Err("internal compiler error: an entry of a map of other kinds".into()) };
                    let m = self.basic(get(vals, *map)?);
                    let e = self.to_i64(get(vals, *entry)?)?;
                    let vkc = self.ctx.i64_type().const_int(vk, false);
                    let w = self.call_rt("mim_map_word_at", &[m.into(), e.into(), vkc.into()])?.ok_or("internal compiler error: mim_map_word_at gave nothing")?.into_int_value();
                    self.of_word(w, vk)?
                }
                Op::Payload(v) => {
                    let o = self.basic(get(vals, *v)?);
                    let x = self.call_rt_ptr("mim_obj_get", &[o.into(), self.ctx.i64_type().const_zero().into()])?;
                    self.as_ty(x, ty, "the value of `let … else`")?
                }
                Op::Unit => self.null(),
                // (no list or record yet: a null reference, owned)
                Op::Null => self.null(),
                Op::Param(n) => {
                    let name = &f.params[*n as usize].0;
                    let l = self.scopes[0].iter().find(|l| l.name == *name).ok_or("internal compiler error: IR parameter without a slot")?;
                    let (slot, lt) = (l.slot, l.ty);
                    let bv = self.b.build_load(self.repr(lt), slot, name).s()?;
                    self.val_of(bv, lt, false)
                }
                // a parameter taken over: owned by the IR from here (its slot
                // cleared, so the function's end does not release it again)
                Op::Take(n) if self.regs_param == Some(*n as usize) => {
                    let name = &f.params[*n as usize].0;
                    let l = self.scopes[0].iter().find(|l| l.name == *name).ok_or("internal compiler error: IR parameter without a slot")?;
                    let slot = l.slot;
                    let p = self.b.build_load(self.ptr, slot, name).s()?.into_pointer_value();
                    self.b.build_store(slot, self.ptr.const_null()).s()?;
                    self.regs_take(i.dst, *n as usize, p)?
                }
                Op::Take(n) => {
                    let name = &f.params[*n as usize].0;
                    let l = self.scopes[0].iter().find(|l| l.name == *name).ok_or("internal compiler error: IR parameter without a slot")?;
                    let (slot, lt) = (l.slot, l.ty);
                    let bv = self.b.build_load(self.repr(lt), slot, name).s()?;
                    self.b.build_store(slot, self.ptr.const_null()).s()?;
                    let bv = if bv.is_pointer_value() { self.countdown_reserve(*n as usize, bv.into_pointer_value())?.into() } else { bv };
                    self.val_of(bv, lt, true)
                }
                // `(x << r | x >>> (32 - r)) & 0xFFFFFFFF`: a 32-bit rotate
                // (x known to fit in 32 bits and r in 1 … 31: its ranges)
                Op::Bin(mimic_syntax::ast::BinOp::BitAnd, a, b)
                    if let Some((x, rr)) = rotate32(f, r, *a, *b)
                        && self.ir_ranges.get(&x.0).is_some_and(|&(lo, hi)| lo >= 0 && hi <= 0xFFFF_FFFF)
                        && self.ir_ranges.get(&rr.0).is_some_and(|&(lo, hi)| lo >= 1 && hi <= 31) =>
                {
                    let (x, rr) = (self.to_i64(get(vals, x)?)?, self.to_i64(get(vals, rr)?)?);
                    let v = self.rotl32(x, rr)?;
                    self.as_ty(V::I(v), ty, "operator result")?
                }
                // a sized whole number involved: its wrapping arithmetic
                // bytes read one after another and joined by shifts into a
                // big-endian number (`(d[i] << 8) | d[i + 1]`, a bit
                // pattern's field): one load of 2, 4 or 8 bytes and a swap
                Op::Bin(mimic_syntax::ast::BinOp::BitOr, ..) if let Some(x) = self.be_read(f, i.dst, vals)? => self.as_ty(x, ty, "operator result")?,
                Op::Bin(op, a, b) if matches!(i.ty, mimic_ir::Ty::Int(_) | mimic_ir::Ty::F32) || matches!(get(vals, *a)?, V::N(..) | V::F32(_)) || matches!(get(vals, *b)?, V::N(..) | V::F32(_)) => {
                    let (x, y) = (get(vals, *a)?, get(vals, *b)?);
                    let num_ty = |v: &V| match v {
                        V::N(_, k) => Ty::int(*k),
                        V::F32(_) => Ty::F32,
                        V::F(_) => Ty::F64,
                        V::B(_) => Ty::Bool,
                        _ => Ty::I64,
                    };
                    self.narrow_binary(*op, x, num_ty(&x), y, num_ty(&y), ty)?
                }
                Op::Un(op, a) if let mimic_ir::Ty::Int(k) = i.ty => {
                    let x = get(vals, *a)?;
                    if *op == mimic_syntax::ast::UnOp::Abs && !k.signed() {
                        self.wrap_to(x, ty)?
                    } else {
                        let r = self.scalar_unary(*op, x)?;
                        self.wrap_to(r, ty)?
                    }
                }
                // a complex number on either side: in registers, as the old
                // path does (+ - × ÷ give one, == ≠ a truth value)
                Op::Bin(op, a, b) if matches!(i.ty, mimic_ir::Ty::Cplx(_)) || matches!(get(vals, *a)?, V::C(..)) || matches!(get(vals, *b)?, V::C(..)) => self.cplx_binary(*op, get(vals, *a)?, get(vals, *b)?, ty)?,
                Op::Bin(op, a, b) => {
                    // `div`, `%`: a dividend not negative and a positive
                    // divisor, known by their ranges: a plain division
                    let known = match (op, self.ir_ranges.get(&a.0), self.ir_ranges.get(&b.0)) {
                        (mimic_syntax::ast::BinOp::IntDiv | mimic_syntax::ast::BinOp::Mod, Some(x), Some(y)) if x.0 >= 0 && y.0 > 0 => Some(self.ctx.bool_type().const_int(1, false)),
                        _ => None,
                    };
                    let r = self.scalar_binary_known(*op, get(vals, *a)?, get(vals, *b)?, known)?;
                    self.as_ty(r, ty, "operator result")?
                }
                // (an f32: computed as an f64, rounded back, as `narrow_binary`)
                Op::Un(op, a) if i.ty == mimic_ir::Ty::F32 => {
                    let x = self.widen(get(vals, *a)?)?;
                    let r = self.scalar_unary(*op, x)?;
                    self.narrow_to(r, Ty::F32, "operator result")?
                }
                Op::Un(op, a) => {
                    let r = self.scalar_unary(*op, get(vals, *a)?)?;
                    self.as_ty(r, ty, "operator result")?
                }
                // (checked where narrower, as a `let` of the old path)
                Op::Convert(a) => self.as_ty(get(vals, *a)?, ty, "value")?,
                // views of bytes handed on: the callee's version over views (bview.rs)
                Op::Call { site, callee, args, moves, views, .. } if !views.is_empty() => {
                    let a = args.iter().map(|v| get(vals, *v)).collect::<R<Vec<_>>>()?;
                    let r = self.bview_call(*site, *callee, a, moves, views)?;
                    self.as_ty(r, ty, "value")?
                }
                Op::Call { site, callee, args, moves, .. } => {
                    // an owned value at its last use, to a callee that takes
                    // it over: handed over as it is; any other lent (a callee
                    // that takes its parameter over gets its own reference:
                    // the call retains a lent value it hands over)
                    let a = args
                        .iter()
                        .zip(moves)
                        .map(|(v, m)| {
                            get(vals, *v).map(|x| match x {
                                V::P(p, true) if !m => V::P(p, false),
                                x => x,
                            })
                        })
                        .collect::<R<Vec<_>>>()?;
                    // a tuple holding values on the heap, taken apart at once:
                    // the version giving its parts where there is one, else
                    // the tuple's parts taken out of it (each owned)
                    let mut chars_alt = args.iter().enumerate().find_map(|(j, v)| self.ir_chars.get(&v.0).filter(|(jj, _)| *jj == j).map(|(_, ascii)| crate::chars::CharsAlt::Branch(j, *ascii)));
                    // (a chars value that may be its text, handed to a
                    // function reading it as a view: its version over the
                    // text where it is one, chars.rs)
                    let mut dual_call = false;
                    if chars_alt.is_none()
                        && let Some(j) = args.iter().position(|v| self.ir_dual.contains(&v.0))
                        && let V::P(p, _) = a[j]
                    {
                        let text = self.is_text_ptr(p)?;
                        chars_alt = Some(crate::chars::CharsAlt::Branch(j, text));
                        dual_call = true;
                    }
                    // (in the version giving parts, a call whose tuple is the
                    // function's result in a branch: its parts asked of it
                    // as such, so a function calling itself last stays a
                    // loop, no tuple made at each level)
                    let tail_parts = match i.ty {
                        mimic_ir::Ty::Rec(t @ Ty::Tup(_)) if self.parts_mode && r.result == Some(i.dst) && t == self.cur_ret && tail_regions(f).contains(&(r as *const Region)) => Some(t),
                        _ => None,
                    };
                    if let Some(tt) = match i.ty {
                        mimic_ir::Ty::Parts(tt) => Some(tt),
                        _ => tail_parts,
                    } {
                        let Ty::Tup(tid) = tt else { return Err("internal compiler error: IR parts of a value not a tuple".into()) };
                        self.want_parts_site = Some(*site);
                        self.chars_alt = chars_alt;
                        let r = self.call_user(*site, *callee, a);
                        self.want_parts_site = None;
                        let r = r?;
                        let sv = match self.parts_result.take() {
                            Some(sv) => sv,
                            None => self.unpack_parts(r, &mimic_check::types::tuple_elems(tid))?,
                        };
                        V::R(sv, tt)
                    } else if dual_call {
                        self.chars_alt = chars_alt;
                        let r = self.call_user(*site, *callee, a)?;
                        self.as_ty(r, ty, "value")?
                    } else if let Some(&(_, len, room)) = args.iter().find(|v| self.regs_vals.contains(&v.0)).and_then(|v| self.reg_lists.get(&v.0)) {
                        // (the function calling itself with its list kept in
                        // registers: regs.rs)
                        self.regs_alt = Some((len, room));
                        let r = self.call_user(*site, *callee, a)?;
                        self.as_ty(r, ty, "value")?
                    } else if let Some(k) = self.cur_spec.as_ref().and_then(|s| s.calls.get(site).cloned())
                        && a.len() == k.1.len()
                        && matches!(self.p.fns[*callee].kind, mimic_check::FnKind::User(_))
                        && !(0..a.len()).any(|j| self.cur_spec.as_ref().is_some_and(|s| s.converts.contains(&(*site, j))))
                        && self.view_ok(&k)
                    {
                        // a function that only looks into its texts: over views (view.rs)
                        let r = self.view_call_vals(&k, a)?;
                        self.as_ty(r, ty, "value")?
                    } else {
                        self.chars_alt = chars_alt;
                        // (a list it gives that stays here: made in a block
                        // of this function, by the callee's `.into` version)
                        if chars_alt.is_none()
                            && let Some(cap) = self.stack_of(f, i.dst)
                        {
                            self.into_alt = Some(self.block_of(f, i.dst, cap)?);
                        }
                        let r = self.call_user(*site, *callee, a);
                        self.into_alt = None;
                        self.as_ty(r?, ty, "value")?
                    }
                }
                // another reference to a list or record that lives on
                Op::Share(v) => match get(vals, *v)? {
                    V::P(p, _) => self.own(V::P(p, false))?,
                    x => x,
                },
                // a part of a call's parts: a value on the heap owned
                Op::Part(v, k) => {
                    let V::R(sv, tt) = get(vals, *v)? else { return Err("internal compiler error: IR part of a call that gave no parts".into()) };
                    let Ty::Tup(tid) = tt else { return Err("internal compiler error: IR parts of a value not a tuple".into()) };
                    let es = mimic_check::types::tuple_elems(tid);
                    let x = self.b.build_extract_value(sv, *k, "").s()?;
                    let part = self.val_of(x, es[*k as usize], true);
                    self.as_ty(part, ty, "part of the result")?
                }
                // (pushes and calls of itself in both branches, regs.rs)
                Op::If { cond, then, els } if self.regs_fold_ok(r, i, then, els) => {
                    let v = self.regs_fold(f, get(vals, *cond)?, then, els, vals)?;
                    self.as_ty(v, ty, "value")?
                }
                Op::If { cond, then, els } => self.ir_if(f, ty, i.dst, (*cond, get(vals, *cond)?), then, els, vals)?,
                // a function calling itself, inlined as a loop over the
                // record its step keeps in registers: from those registers
                // to new ones
                Op::Loop { init, var, count, index, done, step, extra, .. } if !extra.is_empty() && self.reg_recs.contains_key(&init.0) => {
                    self.loop_open(*var, *index, *count, done.as_ref(), step)?;
                    self.ir_index = *index;
                    let mimic_ir::Ty::Rec(Ty::Obj(t)) = i.ty else { return Err("internal compiler error: a loop carrying numbers not over a record".into()) };
                    let t = mimic_check::types::obj_tid(t) as u32;
                    let kinds = self.reg_fields(t as usize).ok_or("internal compiler error: a record loop's fields not kept in registers")?;
                    let from = self.reg_recs[&init.0].clone();
                    let ex = extra.iter().map(|x| get(vals, *x)).collect::<R<Vec<_>>>()?;
                    let count = count.map(|c| get(vals, c)).transpose()?;
                    let (v, rr) = self.ir_loop_rec(f, t as usize, kinds, V::P(from.shell, true), Some(from), None, None, &ex, *var, count, done.as_ref(), step, vals)?;
                    self.reg_recs.insert(i.dst.0, rr);
                    self.loop_close();
                    v
                }
                // a loop gathering its state with an associative operator:
                // over the cores when long (assoc.rs)
                Op::Loop { .. } if let Some(a) = self.assoc_here(f, i, vals) => self.ir_assoc(f, i, a, vals)?,
                // one keeping its running values too: two passes (assoc.rs)
                Op::Loop { .. } if let Some(s) = self.scan_here(f, i, vals) => self.ir_scan(f, i, s, vals)?,
                Op::Loop { .. } => self.ir_loop_inst(f, i, ty, vals)?,
                // parts made one value (a loop's state): each value on the
                // heap owned by it, handed over or with a reference of its own
                Op::Pack { parts, moves } => {
                    let mimic_ir::Ty::Parts(Ty::Tup(t)) = i.ty else { return Err("internal compiler error: a pack not of parts".into()) };
                    let es = mimic_check::types::tuple_elems(t);
                    let st = self.parts_struct(&es);
                    let mut out = st.get_undef();
                    for (k, ((v, m), et)) in parts.iter().zip(moves).zip(&es).enumerate() {
                        let x = match get(vals, *v)? {
                            V::P(p, true) if !m => V::P(p, false),
                            x => x,
                        };
                        let x = self.as_ty(x, *et, "part")?;
                        let x = self.own(x)?;
                        out = self.b.build_insert_value(out, self.basic(x), k as u32, "").s()?.into_struct_value();
                    }
                    V::R(out, Ty::Tup(t))
                }
                // a value kept in registers: a short list, or a tuple or
                // record as a struct of its parts
                Op::Make(xs) => {
                    let parts = mimic_ir::parts(self.p, ty).ok_or("internal compiler error: IR value in registers")?;
                    let mut ps = Vec::new();
                    for (x, pt) in xs.iter().zip(&parts) {
                        ps.push(self.as_ty(get(vals, *x)?, *pt, "part")?);
                    }
                    match mimic_ir::short_list(ty) {
                        Some((el, _)) => self.fixed_from(el, &ps)?,
                        None => {
                            let mut out = self.repr(ty).into_struct_type().get_undef();
                            for (k, v) in ps.into_iter().enumerate() {
                                out = self.b.build_insert_value(out, self.basic(v), k as u32, "").s()?.into_struct_value();
                            }
                            V::R(out, ty)
                        }
                    }
                }
                // an expression the IR does not cover yet: the old path
                // compiles it here, its variables the IR's values (lent: in
                // slots of their own, never released from there)
                Op::Embed { expr, uses, lazies, moves, fork, .. } => {
                    // SAFETY: the syntax tree outlives the compile
                    let e: &mimic_syntax::ast::Expr = unsafe { &**expr };
                    let mut locals = Vec::new();
                    let mut moved = Vec::new();
                    // (reading a text view: what it points into is not moved
                    // away by the expression, released after it if owned)
                    let reads_view = uses.iter().any(|u| u.2 == mimic_ir::Ty::View);
                    for ((name, v, t), m) in uses.iter().zip(moves) {
                        // a text view: a view local, its bytes and length in
                        // slots of their own (view.rs reads it as such)
                        if *t == mimic_ir::Ty::View {
                            let V::R(sv, _) = get(vals, *v)? else { return Err("internal compiler error: an IR text view not of its bytes and length".into()) };
                            let a = self.b.build_extract_value(sv, 0, "").s()?;
                            let n = self.b.build_extract_value(sv, 1, "").s()?;
                            let slot = self.entry_alloca(Ty::Arr(El::Char, 0), name)?;
                            let len = self.view_alloca()?;
                            self.b.build_store(slot, a).s()?;
                            self.b.build_store(len, n).s()?;
                            self.view_lens.insert(slot, len);
                            locals.push(crate::Local { name: name.clone(), slot, ty: Ty::Arr(El::Char, 0), owned: false, mutable: false, moves: false, range: None });
                            continue;
                        }
                        let ct = checker_ty(*t);
                        // a number keeps its range (range.rs)
                        let rng = if ct == crate::Ty::I64 { self.ir_ranges0.get(&v.0).copied() } else { None };
                        // its last use: owned by the expression's slot, moved
                        // on where the old path can, released after it if not.
                        // (Not in `main`'s own body for a list of values on
                        // the heap or a record read by an expression giving
                        // a number or nothing: the process exits next and
                        // nothing there is freed; moved, the expression gave
                        // back each of its values, `csv`'s 2 million fields.
                        // One giving a list or a record takes it on, in place:
                        // `ps ¨ step` changes each record where it is)
                        let exit_keep = self.ir_exit_top.contains(&(r as *const mimic_ir::Region as usize))
                            && matches!(ty, Ty::I64 | Ty::F64 | Ty::Bool | Ty::Unit | Ty::Int(_) | Ty::I32 | Ty::F32)
                            && matches!(ct, crate::Ty::Obj(_) | crate::Ty::Tup(_) | crate::Ty::Map(_) | crate::Ty::Arr(El::Str | El::Rows(_) | El::Obj(_) | El::Tup(_), _));
                        if *m && !exit_keep {
                            // (a value the IR counts as owned may be lent here: a
                            // field read off a borrowed record, `a = f.opt` of a
                            // parameter, has no reference of its own; the
                            // expression is given one, or it would release the
                            // record's field and the record release it again)
                            let x = self.own(get(vals, *v)?)?;
                            let slot = self.entry_alloca(ct, name)?;
                            self.b.build_store(slot, self.basic(x)).s()?;
                            if let Some(site) = self.let_move_site(name, &[], Some(e)) {
                                self.move_at.insert(site);
                            }
                            if let Some(r) = self.ir_elems.get(&v.0).copied() {
                                self.elem_slots.insert(slot, r);
                            }
                            if let Some(xs) = self.ir_consts.get(&v.0).cloned() {
                                self.const_slots.insert(slot, xs);
                            }
                            self.recs_slot(slot, *v, ct);
                            moved.push(crate::Local { name: name.clone(), slot, ty: ct, owned: true, mutable: false, moves: !reads_view, range: None });
                            locals.push(crate::Local { name: name.clone(), slot, ty: ct, owned: true, mutable: false, moves: !reads_view, range: rng });
                            continue;
                        }
                        // a parameter read as it is: its own slot (never
                        // written while the function runs, and a record in
                        // registers is not copied once per embed)
                        let own = f.body.insts.iter().find(|i| i.dst == *v).and_then(|i| match i.op {
                            Op::Param(n) if !takes(&f.body, n) => self.scopes[0].iter().find(|l| l.name == f.params[n as usize].0 && l.ty == ct).map(|l| l.slot),
                            _ => None,
                        });
                        if let Some(slot) = own {
                            locals.push(crate::Local { name: name.clone(), slot, ty: ct, owned: false, mutable: false, moves: false, range: None });
                            continue;
                        }
                        let val = get(vals, *v)?;
                        let slot = self.entry_alloca(ct, name)?;
                        self.b.build_store(slot, self.basic(val)).s()?;
                        if let Some(r) = self.ir_elems.get(&v.0).copied() {
                            self.elem_slots.insert(slot, r);
                        }
                        if let Some(xs) = self.ir_consts.get(&v.0).cloned() {
                            self.const_slots.insert(slot, xs);
                        }
                        self.recs_slot(slot, *v, ct);
                        locals.push(crate::Local { name: name.clone(), slot, ty: ct, owned: false, mutable: false, moves: false, range: rng });
                    }
                    self.scopes.push(locals);
                    // the lazy lets it reads: fused where it reads them
                    let lazy_mark = self.lazies.len();
                    let sunk_mark = self.sunk.len();
                    self.install_lazies(lazies);
                    // (a run of independent calls, this the first: started
                    // here in parallel, as `fork_lets` does; each embedding
                    // of one then takes its result)
                    if !fork.is_empty() {
                        self.fork_site(fork)?;
                    }
                    // (`chars(s)` handed to a function reading it as a view:
                    // the text itself where it is ASCII, see chars.rs)
                    let chars_j = if self.prelude_call(e, "chars").is_some() && !self.ir_dual.contains(&i.dst.0) { self.ir_chars_use(&f.body, r, i) } else { None };
                    // (a chars value read through this expression: the
                    // old path's chars variable, chars.rs)
                    let dual_name = uses.iter().find(|(_, v, _)| self.ir_dual.contains(&v.0)).map(|(n, _, _)| n.clone());
                    let saved_dual = match dual_name {
                        Some(n) => self.dual.replace((n, crate::chars::Dual::Unknown)),
                        None => self.dual.clone(),
                    };
                    // (a text kept as a view: its bytes and length, nothing made)
                    if i.ty == mimic_ir::Ty::View {
                        let mut temps = Vec::new();
                        let w = self.view_arg(e, Ty::Arr(El::Char, 0), &mut temps, &mut Vec::new())?;
                        let crate::view::W::T(a, n) = w else { return Err("internal compiler error: an IR text view that is not a text".into()) };
                        if !temps.is_empty() {
                            return Err("internal compiler error: an IR text view of a text made for it".into());
                        }
                        self.dual = saved_dual;
                        self.lazies.truncate(lazy_mark);
                        self.sunk.truncate(sunk_mark);
                        self.scopes.pop();
                        let st = self.ctx.struct_type(&[self.ptr.into(), self.ctx.i64_type().into()], false);
                        let sv = self.b.build_insert_value(st.get_undef(), a, 0, "").s()?.into_struct_value();
                        let sv = self.b.build_insert_value(sv, n, 1, "").s()?.into_struct_value();
                        if !self.ir_exit_top.contains(&(r as *const mimic_ir::Region as usize)) {
                            self.release_scope(&moved)?;
                        }
                        return Ok(V::R(sv, Ty::Arr(El::Char, 0)));
                    }
                    // (a list of records only other expressions read, each
                    // by `¨`: may be stored flat, fuse.rs `fused_each_obj`)
                    let recs_ok = matches!(ty, Ty::Arr(El::Obj(_), _)) && matches!(e.kind, mimic_syntax::ast::ExprKind::Prim { prim: mimic_syntax::glyphs::Prim::Each, .. }) && only_embedded(&f.body, i.dst);
                    let saved_recs = (std::mem::replace(&mut self.recs_out, recs_ok.then(|| mimic_check::types::id(e))), std::mem::replace(&mut self.recs_made, false));
                    let out = match chars_j {
                        Some(j) => self.chars_arg(e).map(|(v, ascii)| {
                            self.ir_chars.insert(i.dst.0, (j, ascii));
                            v
                        }),
                        None if self.ir_dual.contains(&i.dst.0) => self.chars_arg(e).map(|(v, _)| v),
                        // whole numbers computed element by element, wanted
                        // as bytes or a sized type: written so in their loop
                        None if let Ty::Arr(el @ (El::U8 | El::Int(_)), _) = ty
                            && crate::fuse::num_el(self.ty_of(e)) == Some(El::I64)
                            && self.is_fae(e) =>
                        {
                            self.fused_as(e, el)
                        }
                        None => self.expr(e),
                    };
                    self.dual = saved_dual;
                    let recs_made = std::mem::replace(&mut self.recs_made, saved_recs.1);
                    self.recs_out = saved_recs.0;
                    if recs_made {
                        self.ir_recs.insert(i.dst.0);
                    }
                    self.lazies.truncate(lazy_mark);
                    self.sunk.truncate(sunk_mark);
                    self.scopes.pop();
                    // (`[:]` given a typed map's type: made typed)
                    let out = self.typed_map_lit(out?, e, ty)?;
                    // (it may have ended the block: a return, a panic)
                    if self.terminated() {
                        self.dead_block();
                    }
                    // (in main's body: the process exits next, as for main's
                    // own values; `ls`, 1.6 million strings in http_parse,
                    // was freed one by one just before the exit)
                    if !self.ir_exit_top.contains(&(r as *const mimic_ir::Region as usize)) {
                        self.release_scope(&moved)?;
                    }
                    // (records stored flat: as they are, read only by `¨`s)
                    let et = self.ty_of(e);
                    if recs_made {
                        out
                    } else if matches!((et, ty), (Ty::Arr(El::I64 | El::Bool | El::I32 | El::Int(_), _), Ty::Arr(El::U8, _)) | (Ty::Arr(El::U8 | El::I32 | El::Int(_), _), Ty::Arr(El::I64 | El::F64, _)))
                        || crate::list_conv(et, ty).is_some_and(|(_, d)| d >= 2 || crate::dynish(et))
                    {
                        let what = self.let_named(e);
                        self.convert_slot(out, et, ty, &what)?
                    } else {
                        let what = self.let_named(e);
                        self.as_ty(out, ty, &what)?
                    }
                }
                // a list's length, from its header (a list passed in: never
                // owned here, so nothing to release)
                Op::Len(v) if self.reg_lists.contains_key(&v.0) => V::I(self.reg_lists[&v.0].1),
                Op::Len(v) => {
                    self.ir_loops.lens.insert(i.dst.0, v.0);
                    // (a list made before the loop: its length read there)
                    if let V::P(p, _) = get(vals, *v)?
                        && let Some((_, n)) = self.loop_hdr(*v, p, i.dst)?
                    {
                        V::I(n)
                    } else {
                        let b = self.boxed(get(vals, *v)?)?;
                        let p = self.basic(b).into_pointer_value();
                        let i64t = self.ctx.i64_type();
                        let n = self.b.build_load(i64t, self.b.build_struct_gep(self.val_ty(), p, 3, "").s()?, "len").s()?.into_int_value();
                        V::I(n)
                    }
                }
                // a reduction: the fused engine's kernel over the one list
                // (lent to it)
                Op::Reduce(p, t, el) => {
                    let vals: &Vec<Option<V<'ctx>>> = vals;
                    // (reading a chars value that may be its text: made for
                    // each, chars.rs)
                    if let Some((name, at)) = self.ir_dual_of(t, vals)? {
                        self.ir_twice(&name, at, ty, &mut |cg| cg.reduce_tree(*p, t, &|v| get(vals, v), *el, i.span))?
                    } else {
                        let out = self.reduce_tree(*p, t, &|v| get(vals, v), *el, i.span)?;
                        self.reduced_as(*p, out, ty)?
                    }
                }
                // a record on the heap, built as the code generator builds one:
                // a value the IR moves in becomes the record's, any other is
                // lent (the record takes a reference of its own)
                // a tuple the function returns, in its version giving its
                // parts: the parts themselves, each owned (no tuple made)
                Op::Record { tid: usize::MAX, fields, moves, .. } if self.parts_mode && r.result == Some(i.dst) && tail_regions(f).contains(&(r as *const Region)) => {
                    let Ty::Tup(tt) = ty else { return Err("internal compiler error: a tuple of another type".into()) };
                    let es = mimic_check::types::tuple_elems(tt);
                    let mut out = self.parts_struct(&es).get_undef();
                    for (k, ((v, m), et)) in fields.iter().zip(moves).zip(&es).enumerate() {
                        let x = match get(vals, *v)? {
                            V::P(p, true) if !m => V::P(p, false),
                            x => x,
                        };
                        let x = self.as_ty(x, *et, "part of the result")?;
                        let x = self.own(x)?;
                        out = self.b.build_insert_value(out, self.basic(x), k as u32, "").s()?.into_struct_value();
                    }
                    V::R(out, ty)
                }
                // a variant without fields: the program's one constant
                Op::Record { tid, var: Some(v), fields, .. } if fields.is_empty() => self.unit_variant(*tid, *v as usize)?,
                Op::Record { tid, var, fields, moves } => {
                    let vs = fields
                        .iter()
                        .zip(moves)
                        .map(|(v, m)| {
                            get(vals, *v).map(|x| match x {
                                V::P(p, true) if !m => V::P(p, false),
                                x => x,
                            })
                        })
                        .collect::<R<Vec<_>>>()?;
                    // (only starting a loop that keeps it in registers: not
                    // made, the loop starts from these values)
                    if var.is_none() && self.seed_unmade(r, i) && vs.iter().zip(fields).all(|(x, v)| !matches!(def_in(&f.body, *v).map(|d| d.ty), Some(mimic_ir::Ty::List(_))) || matches!(x, V::P(..))) {
                        self.ir_seeds.insert(i.dst.0, vs);
                        self.null()
                    } else {
                        self.construct(*tid, var.map(|v| v as usize), vs)?
                    }
                }
                // a field read in place: a number stored raw loaded, else
                // borrowed from a borrowed record, its own reference from an
                // owned one (released after its last use, as any)
                // a field of a loop's last record not made: from its
                // registers (a list borrowed, or a reference of its own)
                Op::Field { base: b, k, borrow, .. } if self.ir_unmade.contains_key(&b.0) => match self.ir_unmade[&b.0].fields[*k as usize] {
                    RegField::Num(x, t) => self.val_of(x, t, false),
                    RegField::List(p, ..) if *borrow => V::P(p, false),
                    RegField::List(p, ..) => self.own(V::P(p, false))?,
                },
                Op::Field { base: b, k, .. } if self.reg_recs.contains_key(&b.0) => match self.reg_recs[&b.0].fields[*k as usize] {
                    RegField::Num(x, t) => self.val_of(x, t, false),
                    // (a list of bytes: read as any list, its length written
                    // into its header first)
                    RegField::List(p, n, _) if self.field_is_bytes(self.reg_recs[&b.0].tid, *k as usize) => {
                        self.reg_sync(p, n)?;
                        V::P(p, false)
                    }
                    RegField::List(p, n, room) => {
                        self.reg_lists.insert(i.dst.0, (p, n, room));
                        V::P(p, false)
                    }
                },
                Op::Field { base: b, tid, var, k, borrow, take } => {
                    let base = get(vals, *b)?;
                    let tid = *tid;
                    let raw = self.raw_field(tid, var.map(|v| v as usize), *k as usize);
                    // a field read at every step of a loop that grows a
                    // list, from a record made before the loop, borrowed
                    // (no reference of its own taken): read once, in the
                    // block before the loop. The record cannot change while
                    // the loop borrows it, but the call growing the list
                    // when it has no room kept LLVM from moving the read
                    // out, and a list read from the field had its header
                    // read again at every step (loop_hdr takes lists made
                    // before the loop only): huffman's decoder read two
                    // slots and two lengths a bit. (In a loop with no such
                    // call LLVM moves the read out itself; moved here too,
                    // kmp's search ran 0.5% more instructions. Nor in a
                    // loop inside another, whose block before it runs at
                    // every step of the outer one: levenshtein's row of
                    // cells, reading the grid's last row, ran 2.4% more
                    // instructions on x86.)
                    // (only a read that is loads and no branch, nothing
                    // converted: a number stored raw, a list of numbers, a
                    // text; a boxed number was unboxed by a branch, which
                    // cannot go before the block's end; wasm32 keeps
                    // numbers boxed)
                    let plain = match raw {
                        Some(el) => matches!(el, El::I64 | El::F64 | El::Bool) && matches!(ty, Ty::I64 | Ty::F64 | Ty::Bool),
                        None => !matches!(i.ty, mimic_ir::Ty::I64 | mimic_ir::Ty::F64 | mimic_ir::Ty::Bool) && matches!(ty, Ty::Arr(El::I64 | El::F64 | El::U8 | El::Bool | El::Char, 0)),
                    };
                    let hoisted = loop_fields()
                        && plain
                        && var.is_none()
                        && !*take
                        && (raw.is_some() || *borrow || !matches!(base, V::P(_, true)))
                        && self.ir_loops.open.len() == 1
                        && self.ir_loops.open.last().is_some_and(|t| t.grows && !t.inside.contains(&b.0) && t.always.contains(&i.dst.0));
                    let here = self.b.get_insert_block().ok_or("internal compiler error: no block")?;
                    if hoisted {
                        let pre = self.ir_loops.open.last().map(|t| t.pre).ok_or("internal compiler error: no loop")?;
                        match pre.get_terminator() {
                            Some(t) => self.b.position_before(&t),
                            None => self.b.position_at_end(pre),
                        }
                        if let Some(top) = self.ir_loops.open.last_mut() {
                            top.inside.remove(&i.dst.0);
                        }
                    }
                    let p = self.basic(base).into_pointer_value();
                    let fp = self.slot_ptr(p, *k as usize)?;
                    let out = if let Some(el) = raw {
                        let x = self.load_raw(fp, el)?;
                        self.as_ty(x, ty, "field")?
                    } else {
                        let x = self.b.build_load(self.ptr, fp, "field").s()?;
                        self.tbaa(x, "slot")?;
                        let x = x.into_pointer_value();
                        // (a number boxed, a tuple's part: read as it is,
                        // no reference of its own taken to unbox it)
                        let v = if matches!(i.ty, mimic_ir::Ty::I64 | mimic_ir::Ty::F64 | mimic_ir::Ty::Bool) {
                            V::P(x, false)
                        } else if let (V::P(_, true), true) = (base, *take) {
                            // the field's last read (own.rs field_takes): taken
                            // out when the record is held once, else a
                            // reference of its own as usual
                            let one = self.rc_is_one(b.0, p)?;
                            let fun = self.cur_fn.unwrap();
                            let take_bb = self.ctx.append_basic_block(fun, "field_take");
                            let share_bb = self.ctx.append_basic_block(fun, "field_share");
                            let got_bb = self.ctx.append_basic_block(fun, "field_got");
                            self.b.build_conditional_branch(one, take_bb, share_bb).s()?;
                            self.b.position_at_end(take_bb);
                            self.b.build_store(fp, self.ptr.const_null()).s()?;
                            self.b.build_unconditional_branch(got_bb).s()?;
                            self.b.position_at_end(share_bb);
                            self.call_rt("mim_retain", &[x.into()])?;
                            self.b.build_unconditional_branch(got_bb).s()?;
                            self.b.position_at_end(got_bb);
                            V::P(x, true)
                        } else if let (V::P(_, true), false) = (base, *borrow) {
                            self.call_rt("mim_retain", &[x.into()])?;
                            V::P(x, true)
                        } else {
                            V::P(x, false)
                        };
                        self.as_ty(v, ty, "field")?
                    };
                    if hoisted {
                        self.b.position_at_end(here);
                    }
                    out
                }
                // `{ r with … }` (in place when the record is held once, else
                // on a copy): the base handed over when the IR moves it there,
                // else a reference of its own; each new value moved in or lent,
                // as a record's
                Op::With { base, fields, moved: true, changes, .. } if self.reg_recs.contains_key(&base.0) => {
                    let r = self.reg_with(self.reg_recs[&base.0].clone(), fields, changes, vals)?;
                    let shell = r.shell;
                    self.reg_recs.insert(i.dst.0, r);
                    V::P(shell, true)
                }
                Op::With { base, tid, var, fields, moved, moves, changes } => {
                    let b = get(vals, *base)?;
                    let b = match b {
                        V::P(p, true) if !moved => V::P(p, false),
                        x => x,
                    };
                    let cur = self.own(self.boxed(b)?)?;
                    let news = fields
                        .iter()
                        .zip(moves)
                        .map(|((k, x), m)| {
                            get(vals, *x).map(|x| match x {
                                V::P(p, owned) => (*k as usize, V::P(p, owned && *m)),
                                x => (*k as usize, x),
                            })
                        })
                        .collect::<R<Vec<_>>>()?;
                    let mut chs = Vec::new();
                    // (lists boxed here from registers for a concat: released after)
                    let mut temps = Vec::new();
                    for (k, cs) in changes {
                        let mut steps = Vec::new();
                        let byte_field = self.field_is_bytes(*tid, *k as usize);
                        for c in cs {
                            steps.push(match c {
                                mimic_ir::Change::Put(i, x) if byte_field => Ch::PutU8(self.to_i64(get(vals, *i)?)?, self.to_i64(get(vals, *x)?)?),
                                mimic_ir::Change::Push(x) if byte_field => Ch::PushU8(self.to_i64(get(vals, *x)?)?),
                                mimic_ir::Change::Put(i, x) => Ch::Put(self.to_i64(get(vals, *i)?)?, self.to_i64(get(vals, *x)?)?),
                                mimic_ir::Change::Push(x) => Ch::Push(self.to_i64(get(vals, *x)?)?),
                                mimic_ir::Change::Fill(x, n) => Ch::Fill(self.to_i64(get(vals, *x)?)?, self.to_i64(get(vals, *n)?)?),
                                mimic_ir::Change::Short(x) if byte_field => {
                                    let (xs, n) = self.short_parts(get(vals, *x)?)?;
                                    Ch::AppendU8(xs, Some(n))
                                }
                                mimic_ir::Change::Short(x) => {
                                    let (xs, n) = self.short_parts(get(vals, *x)?)?;
                                    Ch::Short(xs, n)
                                }
                                mimic_ir::Change::Concat(x) => {
                                    let v = get(vals, *x)?;
                                    // (numbers in registers onto a field of
                                    // bytes: each a byte, stored as one)
                                    if byte_field && let V::A(a, El::I64) = v {
                                        let n = a.get_type().len();
                                        let mut xs = Vec::new();
                                        for k in 0..n {
                                            xs.push(self.to_i64(self.elem_at(a, El::I64, k)?)?);
                                        }
                                        steps.push(Ch::AppendU8(xs, None));
                                        continue;
                                    }
                                    if let V::A(a, El::I64) = v {
                                        let n = a.get_type().len();
                                        let mut xs = Vec::new();
                                        for k in 0..n {
                                            xs.push(self.to_i64(self.elem_at(a, El::I64, k)?)?);
                                        }
                                        steps.push(Ch::Append(xs));
                                        continue;
                                    }
                                    let b = match v {
                                        V::P(..) => v,
                                        _ => {
                                            let b = self.boxed(v)?;
                                            temps.push(b);
                                            b
                                        }
                                    };
                                    Ch::Concat(self.basic(b).into_pointer_value(), false)
                                }
                            });
                        }
                        chs.push((*k as usize, steps));
                    }
                    // (the base's count already read: see `rc_once`)
                    let seen = if *moved { self.rc_once.iter().rev().find(|o| o.0 == base.0).map(|o| o.1) } else { None };
                    let r = self.ir_with(*tid, var.map(|v| v as usize), cur, news, chs, seen)?;
                    for t in temps {
                        self.drop_tmp(t)?;
                    }
                    self.as_ty(r, ty, "record")?
                }
                // put/push of a list of i64: the list handed over when the IR
                // moves it there (in place when held once), else a reference
                // of its own (so a copy)
                Op::Put { list, index, value, moved: true } if self.reg_lists.contains_key(&list.0) => {
                    let (ix, x) = (self.to_i64(get(vals, *index)?)?, self.to_i64(get(vals, *value)?)?);
                    let pre = self.reg_count_check(*list, *index, vals)?;
                    let t = self.reg_lists[&list.0];
                    let r = self.reg_bytes_of(list.0, i.dst.0, |cg| cg.reg_put(t, ix, x, pre))?;
                    self.reg_lists.insert(i.dst.0, r);
                    V::P(r.0, true)
                }
                // a record, a text or a list into a list of them: the list
                // takes a reference of its own to it
                Op::Put { list, index, value, moved } if matches!(i.ty, mimic_ir::Ty::List(Ty::Arr(El::Obj(_) | El::Str | El::Rows(_), _))) => {
                    let ix = self.to_i64(get(vals, *index)?)?;
                    if *moved
                        && let V::R(r, t @ Ty::Obj(_)) = get(vals, *value)?
                        && let Some(p) = self.put_over(get(vals, *list)?, ix, r, t)?
                    {
                        V::P(p, true)
                    } else {
                    // (a record in registers: put on the heap, a value of
                    // its own; one on the heap: another reference to it)
                    let x = match get(vals, *value)? {
                        v @ V::P(..) => {
                            let x = self.basic(v).into_pointer_value();
                            self.call_rt("mim_retain", &[x.into()])?;
                            x
                        }
                        v => {
                            let V::P(x, _) = self.boxed(v)? else { return Err("internal compiler error: a record put on the heap".into()) };
                            x
                        }
                    };
                    let l = self.list_arg(get(vals, *list)?, *moved)?;
                    let f = self.module.get_function("mim_put_handle_own").unwrap_or_else(|| self.module.add_function("mim_put_handle_own", self.ptr.fn_type(&[self.ptr.into(), self.ctx.i64_type().into(), self.ptr.into()], false), Some(inkwell::module::Linkage::External)));
                    let r = self.b.build_call(f, &[l.into(), ix.into(), x.into()], "").s()?.try_as_basic_value().basic().unwrap().into_pointer_value();
                    V::P(r, true)
                    }
                }
                // `m[k] = … m[k] …`: k looked up once, its value computed
                // and stored where the map keeps it (the old path's
                // `map_cells`); a map that keeps its values another way
                // takes the expression and a put
                Op::MapCell { map, name, key, default, expr, uses, cells, moved } => {
                    // SAFETY: the syntax tree outlives the compile
                    let e: &mimic_syntax::ast::Expr = unsafe { &**expr };
                    let t = checker_ty(i.ty);
                    let (Some(class), Some((_, vk))) = (crate::map_key_class(t), crate::map_val_word(t)) else {
                        return Err("internal compiler error: a map cell of other kinds".into());
                    };
                    let i64t = self.ctx.i64_type();
                    let kv = get(vals, *key)?;
                    let k: inkwell::values::BasicMetadataValueEnum = match class {
                        'i' => self.to_i64(kv)?.into(),
                        'f' => self.to_f64(kv)?.into(),
                        _ => {
                            let b = self.boxed(kv)?;
                            self.basic(b).into()
                        }
                    };
                    let dw = match default {
                        Some(d) => self.to_word(get(vals, *d)?, vk)?,
                        None => i64t.const_zero(),
                    };
                    let m = self.list_arg(get(vals, *map)?, *moved)?;
                    let slot = self.entry_alloca(t, name)?;
                    self.b.build_store(slot, m).s()?;
                    let mut locals = vec![crate::Local { name: name.clone(), slot, ty: t, owned: false, mutable: false, moves: false, range: None }];
                    for (n, v, ut) in uses {
                        let ct = checker_ty(*ut);
                        let s = self.entry_alloca(ct, n)?;
                        self.b.build_store(s, self.basic(get(vals, *v)?)).s()?;
                        locals.push(crate::Local { name: n.clone(), slot: s, ty: ct, owned: false, mutable: false, moves: false, range: None });
                    }
                    self.scopes.push(locals);
                    let vkc = i64t.const_int(vk, false);
                    let must = i64t.const_int(default.is_none() as u64, false);
                    let p = self.call_rt(&format!("mim_map_ref_{class}w"), &[slot.into(), k, vkc.into(), dw.into(), must.into()])?.ok_or("internal compiler error: mim_map_ref gave nothing")?.into_pointer_value();
                    let fun = self.cur_fn.ok_or("internal compiler error: a map cell outside a function")?;
                    let fast_bb = self.ctx.append_basic_block(fun, "cell");
                    let slow_bb = self.ctx.append_basic_block(fun, "cell_slow");
                    let done_bb = self.ctx.append_basic_block(fun, "cell_done");
                    let none = self.b.build_is_null(p, "").s()?;
                    self.b.build_conditional_branch(none, slow_bb, fast_bb).s()?;
                    self.b.position_at_end(fast_bb);
                    self.map_cells.push((cells.clone(), crate::Cell::At(p), vk));
                    let v = self.expr(e);
                    self.map_cells.pop();
                    let w = self.to_word(v?, vk)?;
                    self.b.build_store(p, w).s()?;
                    self.b.build_unconditional_branch(done_bb).s()?;
                    self.b.position_at_end(slow_bb);
                    let v = self.expr(e)?;
                    let w = self.to_word(v, vk)?;
                    let cur = self.b.build_load(self.ptr, slot, "").s()?;
                    let out = self.call_rt_ptr(&format!("mim_map_set_{class}w"), &[cur.into(), k, w.into(), vkc.into()])?;
                    self.b.build_store(slot, self.basic(out)).s()?;
                    self.b.build_unconditional_branch(done_bb).s()?;
                    self.b.position_at_end(done_bb);
                    self.scopes.pop();
                    let r = self.b.build_load(self.ptr, slot, "").s()?.into_pointer_value();
                    V::P(r, true)
                }
                // a number or a truth value into a map: the key and the value
                // as themselves, in place where the IR hands the map over
                Op::Put { list, index, value, moved } if matches!(i.ty, mimic_ir::Ty::Rec(Ty::Map(_))) => {
                    let t = checker_ty(i.ty);
                    let (Some(class), Some((_, vk))) = (crate::map_key_class(t), crate::map_val_word(t)) else {
                        return Err("internal compiler error: a put into a map of other kinds".into());
                    };
                    let k: inkwell::values::BasicMetadataValueEnum = match class {
                        'i' => self.to_i64(get(vals, *index)?)?.into(),
                        'f' => self.to_f64(get(vals, *index)?)?.into(),
                        _ => {
                            let b = self.boxed(get(vals, *index)?)?;
                            self.basic(b).into()
                        }
                    };
                    let w = self.to_word(get(vals, *value)?, vk)?;
                    let m = self.list_arg(get(vals, *list)?, *moved)?;
                    let vkc = self.ctx.i64_type().const_int(vk, false);
                    self.call_rt_ptr(&format!("mim_map_set_{class}w"), &[m.into(), k, w.into(), vkc.into()])?
                }
                Op::Put { list, index, value, moved } if i.ty == bytes_ty() => {
                    let (ix, x) = (self.to_i64(get(vals, *index)?)?, self.to_i64(get(vals, *value)?)?);
                    let l = self.list_arg(get(vals, *list)?, *moved)?;
                    V::P(self.ir_change(l, Ch::PutU8(ix, x))?, true)
                }
                // into a list only the loop holds (parts_held_lists): its
                // bounds checked, no question of who else holds it
                Op::Put { list, index, value, moved: true } if self.ir_loops.held.contains(&list.0) && matches!(i.ty, mimic_ir::Ty::List(Ty::Arr(El::I64 | El::F64, 0))) => {
                    let ix = self.to_i64(get(vals, *index)?)?;
                    let x: BasicValueEnum = if i.ty == f64_list_ty() { self.to_f64(get(vals, *value)?)?.into() } else { self.to_i64(get(vals, *value)?)?.into() };
                    let l = self.list_arg(get(vals, *list)?, true)?;
                    let pre = self.reg_count_check(*list, *index, vals)?;
                    V::P(self.held_put(l, ix, x, pre)?, true)
                }
                Op::Put { list, index, value, moved } if i.ty == f64_list_ty() => {
                    let (ix, x) = (self.to_i64(get(vals, *index)?)?, self.to_f64(get(vals, *value)?)?);
                    if *moved {
                        let l = self.list_arg(get(vals, *list)?, true)?;
                        V::P(self.ir_change(l, Ch::PutF64(ix, x))?, true)
                    } else {
                        let l = self.borrowed_list(get(vals, *list)?)?;
                        V::P(self.rt_f64_fn("mim_put_f64", l, Some(ix), x)?, true)
                    }
                }
                Op::Put { list, index, value, moved } => {
                    let (i, x) = (self.to_i64(get(vals, *index)?)?, self.to_i64(get(vals, *value)?)?);
                    if *moved {
                        let l = self.list_arg(get(vals, *list)?, true)?;
                        V::P(self.ir_change(l, Ch::Put(i, x))?, true)
                    } else {
                        // borrowed: a copy with the change (no reference taken)
                        let l = self.borrowed_list(get(vals, *list)?)?;
                        V::P(self.rt_list_fn("mim_put_i64", &[l.into(), i.into(), x.into()])?, true)
                    }
                }
                Op::Push { list, value, moved: true } if self.reg_lists.contains_key(&list.0) => {
                    let x = self.to_i64(get(vals, *value)?)?;
                    let t = self.reg_lists[&list.0];
                    let r = self.reg_bytes_of(list.0, i.dst.0, |cg| cg.reg_push(t, x))?;
                    self.reg_lists.insert(i.dst.0, r);
                    V::P(r.0, true)
                }
                Op::Push { list, value, moved } if i.ty == bytes_ty() => {
                    let x = self.to_i64(get(vals, *value)?)?;
                    let l = self.list_arg(get(vals, *list)?, *moved)?;
                    V::P(self.ir_change(l, Ch::PushU8(x))?, true)
                }
                // a record or a list onto a list of them: the list takes a
                // reference of its own (one in registers is put on the heap
                // first, that value handed over), in place when held once
                Op::Push { list, value, moved } if matches!(i.ty, mimic_ir::Ty::List(Ty::Arr(El::Obj(_) | El::Rows(_), _))) => {
                    let (x, x_owned) = match get(vals, *value)? {
                        v @ V::P(..) => (self.basic(v).into_pointer_value(), false),
                        v => {
                            let V::P(x, _) = self.boxed(v)? else { return Err("internal compiler error: a value pushed onto a list put on the heap".into()) };
                            (x, true)
                        }
                    };
                    let l = self.list_arg(get(vals, *list)?, *moved)?;
                    if self.heap_ok() && self.size.get_bit_width() == 64 {
                        self.push_handle_inline(l, x, x_owned)?
                    } else {
                        let r = self.call_rt_ptr("mim_take_push", &[l.into(), x.into()])?;
                        if x_owned {
                            self.release(x)?;
                        }
                        r
                    }
                }
                Op::Push { list, value, moved: true } if self.ir_loops.held.contains(&list.0) && matches!(i.ty, mimic_ir::Ty::List(Ty::Arr(El::I64 | El::F64, 0))) => {
                    let x: BasicValueEnum = if i.ty == f64_list_ty() { self.to_f64(get(vals, *value)?)?.into() } else { self.to_i64(get(vals, *value)?)?.into() };
                    let l = self.list_arg(get(vals, *list)?, true)?;
                    V::P(self.held_push(l, x)?, true)
                }
                Op::Push { list, value, moved } if i.ty == f64_list_ty() => {
                    let x = self.to_f64(get(vals, *value)?)?;
                    if *moved {
                        let l = self.list_arg(get(vals, *list)?, true)?;
                        V::P(self.ir_change(l, Ch::PushF64(x))?, true)
                    } else {
                        let l = self.borrowed_list(get(vals, *list)?)?;
                        V::P(self.rt_f64_fn("mim_push_f64", l, None, x)?, true)
                    }
                }
                Op::Push { list, value, moved } => {
                    let x = self.to_i64(get(vals, *value)?)?;
                    if *moved {
                        let l = self.list_arg(get(vals, *list)?, true)?;
                        V::P(self.ir_change(l, Ch::Push(x))?, true)
                    } else {
                        let l = self.borrowed_list(get(vals, *list)?)?;
                        V::P(self.rt_list_fn("mim_push_i64", &[l.into(), x.into()])?, true)
                    }
                }
                // concat onto a list kept in registers: its numbers pushed
                Op::Concat { list, value, moved: true } if self.reg_lists.contains_key(&list.0) => {
                    let mut t = self.reg_lists[&list.0];
                    let v = get(vals, *value)?;
                    t = self.reg_bytes_of(list.0, i.dst.0, |cg| {
                        match v {
                            V::A(a, El::I64) => {
                                for j in 0..a.get_type().len() {
                                    let x = cg.to_i64(cg.elem_at(a, El::I64, j)?)?;
                                    t = cg.reg_push(t, x)?;
                                }
                            }
                            v => {
                                let b = cg.boxed(v)?;
                                t = cg.reg_concat(t, cg.basic(b).into_pointer_value())?;
                                if !matches!(v, V::P(..)) {
                                    cg.drop_tmp(b)?;
                                }
                            }
                        }
                        Ok(t)
                    })?;
                    self.reg_lists.insert(i.dst.0, t);
                    V::P(t.0, true)
                }
                // numbers alone (a list written out, a chain of pushes): its
                // header and its numbers written here, in its stack block
                // when it stays in the function (escape.rs), else in a new
                // list
                // bytes written out (a binary's fixed part, `let b: [u8] =
                // [x, y]`): each number checked to be a byte and stored
                Op::Join(ps) if !ps.is_empty() && ps.iter().all(|p| matches!(p, mimic_ir::Piece::Num(_))) && matches!(ty, Ty::Arr(El::U8, _)) => {
                    let i64t = self.ctx.i64_type();
                    let out = self.alloc_vec(crate::fuse::dtype_of(El::U8), i64t.const_int(ps.len() as u64, false))?;
                    let data = self.data_of(out)?.into_pointer_value();
                    // (each checked in order, then stored a word at a time)
                    let mut xs = Vec::new();
                    for (k, p) in ps.iter().enumerate() {
                        let mimic_ir::Piece::Num(x) = *p else { unreachable!() };
                        let x = self.to_i64(get(vals, x)?)?;
                        // (a value outside 0 … 255: stops, as bytes::from does)
                        let bad = self.b.build_int_compare(inkwell::IntPredicate::UGT, x, i64t.const_int(255, false), "").s()?;
                        let fun = self.cur_fn.unwrap();
                        let (fail, ok) = (self.ctx.append_basic_block(fun, "byte_bad"), self.ctx.append_basic_block(fun, "byte_ok"));
                        self.b.build_conditional_branch(bad, fail, ok).s()?;
                        self.b.position_at_end(fail);
                        self.call_rt("mim_byte_fail", &[x.into(), i64t.const_int(k as u64, false).into()])?;
                        self.b.build_unreachable().s()?;
                        self.b.position_at_end(ok);
                        xs.push(x);
                    }
                    self.store_bytes(data, i64t.const_zero(), &xs)?;
                    out
                }
                Op::Join(ps) if !ps.is_empty() && ps.iter().all(|p| matches!(p, mimic_ir::Piece::Num(_))) && !matches!(ty, Ty::Arr(El::U8, _)) => {
                    let i64t = self.ctx.i64_type();
                    let n = i64t.const_int(ps.len() as u64, false);
                    // (of f64: their kind, floats stored)
                    let float = matches!(ty, Ty::Arr(El::F64, _));
                    let dt = if float { crate::fuse::dtype_of(El::F64) } else { 0 };
                    let out = match self.stack_of(f, i.dst) {
                        Some(cap) if ps.len() as u64 <= cap => {
                            let buf = self.block_of(f, i.dst, cap)?;
                            self.stack_header(&self.b, buf, dt, n)?;
                            V::P(buf, true)
                        }
                        _ => self.alloc_vec(dt, n)?,
                    };
                    let data = self.data_of(out)?.into_pointer_value();
                    for (k, p) in ps.iter().enumerate() {
                        let mimic_ir::Piece::Num(x) = *p else { unreachable!() };
                        let x: inkwell::values::BasicValueEnum = if float { self.to_f64(get(vals, x)?)?.into() } else { self.to_i64(get(vals, x)?)?.into() };
                        let et: inkwell::types::BasicTypeEnum = if float { self.ctx.f64_type().into() } else { i64t.into() };
                        let at = unsafe { self.b.build_in_bounds_gep(et, data, &[i64t.const_int(k as u64, false)], "").s()? };
                        let st = self.b.build_store(at, x).s()?;
                        self.tbaa(st, "elem")?;
                    }
                    out
                }
                // bytes joined (a binary built: its bytes written out and
                // its byte lists): the whole length first, then each byte
                // stored and each list copied in, in place
                Op::Join(ps) if matches!(ty, Ty::Arr(El::U8, _)) && ps.iter().all(|p| matches!(p, mimic_ir::Piece::Num(_) | mimic_ir::Piece::Whole(_) | mimic_ir::Piece::Map(_) | mimic_ir::Piece::Part(..))) => {
                    let i64t = self.ctx.i64_type();
                    let i8t = self.ctx.i8_type();
                    let i32t = self.ctx.i32_type();
                    let vt = self.val_ty();
                    let vals: &Vec<Option<V<'ctx>>> = vals;
                    // the lists and their lengths; each map's leaves and
                    // length (in order: none fails or has effects)
                    let mut lists = Vec::new();
                    let mut maps = Vec::new();
                    let mut total = i64t.const_int(ps.iter().filter(|p| matches!(p, mimic_ir::Piece::Num(_))).count() as u64, false);
                    for p in ps {
                        match p {
                            mimic_ir::Piece::Whole(l) => {
                                let lp = self.borrowed_list(get(vals, *l)?)?;
                                let lenp = self.b.build_struct_gep(vt, lp, 3, "").s()?;
                                let n = self.b.build_load(i64t, lenp, "len").s()?.into_int_value();
                                // (a list of bytes: copied as it is; else the runtime's join)
                                lists.push((lp, n, None));
                                total = self.b.build_int_add(total, n, "").s()?;
                            }
                            // (a view's bytes: from its offset)
                            mimic_ir::Piece::Part(l, o, n) => {
                                let lp = self.borrowed_list(get(vals, *l)?)?;
                                let (o, n) = (self.to_i64(get(vals, *o)?)?, self.to_i64(get(vals, *n)?)?);
                                lists.push((lp, n, Some(o)));
                                total = self.b.build_int_add(total, n, "").s()?;
                            }
                            mimic_ir::Piece::Map(t) => {
                                let (root, plan, n) = self.map_plan(t, &|v| get(vals, v), i.span)?;
                                maps.push((root, plan, n));
                                total = self.b.build_int_add(total, n, "").s()?;
                            }
                            _ => {}
                        }
                    }
                    let out = self.alloc_vec(crate::fuse::dtype_of(El::U8), total)?;
                    let data = self.data_of(out)?.into_pointer_value();
                    // the maps first, each written in its place (as they
                    // ran before the join: its numbers checked after)
                    let mut at = i64t.const_zero();
                    let (mut li, mut mi) = (0, 0);
                    for p in ps {
                        match p {
                            mimic_ir::Piece::Num(_) => at = self.b.build_int_add(at, i64t.const_int(1, false), "").s()?,
                            mimic_ir::Piece::Whole(_) | mimic_ir::Piece::Part(..) => {
                                at = self.b.build_int_add(at, lists[li].1, "").s()?;
                                li += 1;
                            }
                            mimic_ir::Piece::Map(_) => {
                                let (root, plan, n) = &maps[mi];
                                mi += 1;
                                let dst = unsafe { self.b.build_in_bounds_gep(i8t, data, &[at], "").s()? };
                                self.map_write(root, plan, El::U8, *n, dst)?;
                                at = self.b.build_int_add(at, *n, "").s()?;
                            }
                            _ => unreachable!(),
                        }
                    }
                    let mut at = i64t.const_zero();
                    let (mut li, mut mi) = (0, 0);
                    // (a run of numbers: each checked in order, then stored
                    // a word at a time when the run ends)
                    let mut run: Vec<IntValue<'ctx>> = Vec::new();
                    for (k, p) in ps.iter().enumerate() {
                        if !matches!(p, mimic_ir::Piece::Num(_)) && !run.is_empty() {
                            at = self.store_bytes(data, at, &run)?;
                            run.clear();
                        }
                        match *p {
                            mimic_ir::Piece::Map(_) => {
                                at = self.b.build_int_add(at, maps[mi].2, "").s()?;
                                mi += 1;
                            }
                            mimic_ir::Piece::Num(x) => {
                                let x = self.to_i64(get(vals, x)?)?;
                                let bad = self.b.build_int_compare(inkwell::IntPredicate::UGT, x, i64t.const_int(255, false), "").s()?;
                                let fun = self.cur_fn.unwrap();
                                let (fail, ok) = (self.ctx.append_basic_block(fun, "byte_bad"), self.ctx.append_basic_block(fun, "byte_ok"));
                                self.b.build_conditional_branch(bad, fail, ok).s()?;
                                self.b.position_at_end(fail);
                                self.call_rt("mim_byte_fail", &[x.into(), i64t.const_int(k as u64, false).into()])?;
                                self.b.build_unreachable().s()?;
                                self.b.position_at_end(ok);
                                run.push(x);
                            }
                            mimic_ir::Piece::Whole(_) | mimic_ir::Piece::Part(..) => {
                                let (lp, n, from) = lists[li];
                                li += 1;
                                // (bytes: their memory; a list of another kind
                                // given as bytes: the runtime's checked copy)
                                let kind_p = self.b.build_struct_gep(vt, lp, 1, "").s()?;
                                let dt = self.b.build_load(i32t, kind_p, "dt").s()?.into_int_value();
                                let is_u8 = self.b.build_int_compare(inkwell::IntPredicate::EQ, dt, i32t.const_int(crate::fuse::dtype_of(El::U8) as u64, false), "").s()?;
                                let fun = self.cur_fn.unwrap();
                                let (fast, slow, done) = (self.ctx.append_basic_block(fun, "join_copy"), self.ctx.append_basic_block(fun, "join_conv"), self.ctx.append_basic_block(fun, "join_next"));
                                self.b.build_conditional_branch(is_u8, fast, slow).s()?;
                                self.b.position_at_end(fast);
                                let src = unsafe { self.b.build_in_bounds_gep(vt, lp, &[i32t.const_int(1, false)], "").s()? };
                                let src = match from {
                                    Some(o) => unsafe { self.b.build_in_bounds_gep(i8t, src, &[o], "").s()? },
                                    None => src,
                                };
                                let dst = unsafe { self.b.build_in_bounds_gep(i8t, data, &[at], "").s()? };
                                self.b.build_memcpy(dst, 1, src, 1, n).s()?;
                                self.b.build_unconditional_branch(done).s()?;
                                self.b.position_at_end(slow);
                                let dst = unsafe { self.b.build_in_bounds_gep(i8t, data, &[at], "").s()? };
                                match from {
                                    Some(o) => {
                                        let cf = self.module.get_function("mim_bytes_part_into").unwrap_or_else(|| self.module.add_function("mim_bytes_part_into", self.ctx.void_type().fn_type(&[self.ptr.into(), i64t.into(), i64t.into(), self.ptr.into()], false), Some(inkwell::module::Linkage::External)));
                                        self.b.build_call(cf, &[lp.into(), o.into(), n.into(), dst.into()], "").s()?;
                                    }
                                    None => {
                                        let cf = self.module.get_function("mim_bytes_into").unwrap_or_else(|| self.module.add_function("mim_bytes_into", self.ctx.void_type().fn_type(&[self.ptr.into(), self.ptr.into()], false), Some(inkwell::module::Linkage::External)));
                                        self.b.build_call(cf, &[lp.into(), dst.into()], "").s()?;
                                    }
                                }
                                self.b.build_unconditional_branch(done).s()?;
                                self.b.position_at_end(done);
                                at = self.b.build_int_add(at, n, "").s()?;
                            }
                            _ => unreachable!(),
                        }
                    }
                    if !run.is_empty() {
                        self.store_bytes(data, at, &run)?;
                    }
                    out
                }
                // a view of a list of numbers other than bytes read whole:
                // its elements made a list of their own
                Op::Join(ps) if let [mimic_ir::Piece::Part(l, o, n)] = ps.as_slice() => {
                    let vals: &Vec<Option<V<'ctx>>> = vals;
                    let lp = self.borrowed_list(get(vals, *l)?)?;
                    let (o, n) = (self.to_i64(get(vals, *o)?)?, self.to_i64(get(vals, *n)?)?);
                    self.call_rt_ptr("mim_list_part", &[lp.into(), o.into(), n.into()])?
                }
                // concats of lists, takes, drops and numbers: one list,
                // made by the runtime from a table of the pieces (in its
                // stack block when it stays in the function and fits)
                Op::Join(ps) => {
                    let i64t = self.ctx.i64_type();
                    let piece = self.ctx.struct_type(&[self.ptr.into(), i64t.into(), i64t.into()], false);
                    let table = self.entry_alloca_ty(piece.array_type(ps.len() as u32).into(), "pieces")?;
                    let vals: &Vec<Option<V<'ctx>>> = vals;
                    // (a map: its length here, a place of that many left for
                    // it, which the runtime says where it is: kind 4)
                    let mut maps = Vec::new();
                    for (k, p) in ps.iter().enumerate() {
                        let (list, n, kind) = match p {
                            mimic_ir::Piece::Whole(l) => (Some(*l), None, 0),
                            mimic_ir::Piece::Take(l, n) => (Some(*l), Some(*n), 1),
                            mimic_ir::Piece::Drop(l, n) => (Some(*l), Some(*n), 2),
                            mimic_ir::Piece::Num(x) => (None, Some(*x), 3),
                            mimic_ir::Piece::Part(..) => return Err("internal compiler error: a view's bytes in a join not of bytes".into()),
                            mimic_ir::Piece::Map(t) => {
                                let (root, plan, n) = self.map_plan(t, &|v| get(vals, v), i.span)?;
                                let at = |cg: &Self, f: u32| unsafe { cg.b.build_in_bounds_gep(piece.array_type(ps.len() as u32), table, &[i64t.const_zero(), i64t.const_int(k as u64, false), cg.ctx.i32_type().const_int(f as u64, false)], "").s() };
                                self.b.build_store(at(self, 0)?, self.ptr.const_null()).s()?;
                                self.b.build_store(at(self, 1)?, n).s()?;
                                self.b.build_store(at(self, 2)?, i64t.const_int(4, false)).s()?;
                                maps.push((k, root, plan, n));
                                continue;
                            }
                        };
                        let xs = match list {
                            // (a list kept in registers: its length written
                            // into its header first)
                            Some(l) if self.reg_lists.contains_key(&l.0) => {
                                let (lp, ln, _) = self.reg_lists[&l.0];
                                self.reg_sync(lp, ln)?;
                                lp
                            }
                            Some(l) => self.borrowed_list(get(vals, l)?)?,
                            None => self.ptr.const_null(),
                        };
                        let n = match n {
                            Some(x) => self.to_i64(get(vals, x)?)?,
                            None => i64t.const_zero(),
                        };
                        let at = |cg: &Self, f: u32| unsafe { cg.b.build_in_bounds_gep(piece.array_type(ps.len() as u32), table, &[i64t.const_zero(), i64t.const_int(k as u64, false), cg.ctx.i32_type().const_int(f as u64, false)], "").s() };
                        self.b.build_store(at(self, 0)?, xs).s()?;
                        self.b.build_store(at(self, 1)?, n).s()?;
                        self.b.build_store(at(self, 2)?, i64t.const_int(kind, false)).s()?;
                    }
                    let np = i64t.const_int(ps.len() as u64, false);
                    // (bytes: each number checked to be one, on the heap)
                    let bytes = matches!(ty, Ty::Arr(El::U8, _));
                    let r = match self.stack_of(f, i.dst) {
                        _ if bytes => {
                            let jf = self.module.get_function("mim_join_u8").unwrap_or_else(|| self.module.add_function("mim_join_u8", self.ptr.fn_type(&[self.ptr.into(), i64t.into()], false), Some(inkwell::module::Linkage::External)));
                            self.b.build_call(jf, &[table.into(), np.into()], "").s()?
                        }
                        Some(cap) => {
                            let buf = self.block_of(f, i.dst, cap)?;
                            let jf = self.module.get_function("mim_join_i64_into").unwrap_or_else(|| self.module.add_function("mim_join_i64_into", self.ptr.fn_type(&[self.ptr.into(), i64t.into(), self.ptr.into(), i64t.into()], false), Some(inkwell::module::Linkage::External)));
                            self.b.build_call(jf, &[table.into(), np.into(), buf.into(), i64t.const_int(cap, false).into()], "").s()?
                        }
                        None => {
                            let jf = self.module.get_function("mim_join_i64").unwrap_or_else(|| self.module.add_function("mim_join_i64", self.ptr.fn_type(&[self.ptr.into(), i64t.into()], false), Some(inkwell::module::Linkage::External)));
                            self.b.build_call(jf, &[table.into(), np.into()], "").s()?
                        }
                    };
                    // each map written where the runtime left its place
                    let el = if bytes { El::U8 } else { El::I64 };
                    for (k, root, plan, n) in &maps {
                        let slot = unsafe { self.b.build_in_bounds_gep(piece.array_type(ps.len() as u32), table, &[i64t.const_zero(), i64t.const_int(*k as u64, false), self.ctx.i32_type().const_zero()], "").s()? };
                        let dst = self.b.build_load(self.ptr, slot, "hole").s()?.into_pointer_value();
                        self.map_write(root, plan, el, *n, dst)?;
                    }
                    V::P(r.try_as_basic_value().basic().unwrap().into_pointer_value(), true)
                }
                Op::Concat { list, value, moved } => {
                    let v = get(vals, *value)?;
                    if *moved {
                        let l = self.list_arg(get(vals, *list)?, true)?;
                        if let V::A(a, El::I64) = v {
                            let mut xs = Vec::new();
                            for j in 0..a.get_type().len() {
                                xs.push(self.to_i64(self.elem_at(a, El::I64, j)?)?);
                            }
                            // (onto a list of bytes: stored as bytes)
                            let c = if matches!(i.ty, mimic_ir::Ty::List(Ty::Arr(El::U8, _))) { Ch::AppendU8(xs, None) } else { Ch::Append(xs) };
                            V::P(self.ir_change(l, c)?, true)
                        } else {
                            let b = self.boxed(v)?;
                            let bytes = matches!(i.ty, mimic_ir::Ty::List(Ty::Arr(El::U8, _)));
                            let r = self.ir_change(l, Ch::Concat(self.basic(b).into_pointer_value(), bytes))?;
                            if !matches!(v, V::P(..)) {
                                self.drop_tmp(b)?;
                            }
                            V::P(r, true)
                        }
                    } else {
                        // borrowed: a new list (no reference taken)
                        let l = self.borrowed_list(get(vals, *list)?)?;
                        let b = self.boxed(v)?;
                        // (a list and a list: not one of rt_list_fn's list-then-numbers)
                        let f = self.module.get_function("mim_std_concat").unwrap_or_else(|| self.module.add_function("mim_std_concat", self.ptr.fn_type(&[self.ptr.into(), self.ptr.into()], false), Some(inkwell::module::Linkage::External)));
                        let r = self.b.build_call(f, &[l.into(), self.basic(b).into()], "").s()?.try_as_basic_value().basic().unwrap().into_pointer_value();
                        if !matches!(v, V::P(..)) {
                            self.drop_tmp(b)?;
                        }
                        V::P(r, true)
                    }
                }
                // a check that stops the program (`⍳` of a negative count)
                Op::Check(c, msg) => {
                    let c = self.truth(get(vals, *c)?)?;
                    self.panic_if(c, msg)?;
                    self.null()
                }
                // an owned list's last use is past: released now
                // a list read off a record kept in registers: the record keeps it
                Op::Drop(v) if self.reg_lists.contains_key(&v.0) => self.null(),
                // (a loop's last record not made: its lists released)
                Op::Drop(v) if self.ir_unmade.contains_key(&v.0) => {
                    for fl in self.ir_unmade[&v.0].fields.clone() {
                        if let RegField::List(p, ..) = fl {
                            self.drop_tmp(V::P(p, true))?;
                        }
                    }
                    self.null()
                }
                Op::Drop(v) => {
                    let x = get(vals, *v)?;
                    // a list of lists of numbers: its rows and itself given
                    // back without the runtime, as on the old path
                    // (release_typed). A caller taken onto the IR by a
                    // helper inlined there released a sudoku grid of nine
                    // rows through mim_release, a row at a time.
                    let rows = self.heap_ok().then(|| def_in(&f.body, *v).map(|d| checker_ty(d.ty))).flatten().filter(|t| self.rows_in(*t));
                    // (a list of bytes: given back without the runtime too)
                    let bytes = || def_in(&f.body, *v).is_some_and(|d| matches!(d.ty, mimic_ir::Ty::List(Ty::Arr(El::U8, _))));
                    match (x, rows) {
                        (V::P(p, true), Some(t)) => self.release_typed(p, t)?,
                        (V::P(p, true), None) if bytes() => self.release_bytes(p)?,
                        (x, _) => self.drop_tmp(x)?,
                    }
                    self.null()
                }
                // a list computed element by element: one loop (owned)
                Op::Map(t) if self.ir_dual_of(t, vals)?.is_some() => {
                    let Ty::Arr(el, _) = ty else { return Err("internal compiler error: an IR map that is not a list".into()) };
                    let vals: &Vec<Option<V<'ctx>>> = vals;
                    let (name, at) = self.ir_dual_of(t, vals)?.ok_or("internal compiler error: chars value")?;
                    self.ir_twice(&name, at, ty, &mut |cg| cg.map_tree(t, &|v| get(vals, v), el, i.span, None))?
                }
                Op::Map(t) => {
                    let Ty::Arr(el, _) = ty else { return Err("internal compiler error: an IR map that is not a list".into()) };
                    let vals: &Vec<Option<V<'ctx>>> = vals;
                    // a list that stays in the function: on its stack (escape.rs),
                    // unless it can be written over a list that dies here
                    let over = self.map_over(r, i, t, el, vals);
                    if over.is_none()
                        && let Some(cap) = self.stack_of(f, i.dst)
                    {
                        let buf = self.block_of(f, i.dst, cap)?;
                        self.stack_out = Some((buf, cap));
                        let v = self.map_tree(t, &|v| get(vals, v), el, i.span, None);
                        self.stack_out = None;
                        v?
                    } else {
                        self.map_tree(t, &|v| get(vals, v), el, i.span, over)?
                    }
                }
                // an element, as the code generator reads a typed list (its
                // kind checked, one bounds check)
                Op::Index(v, k, _, _) if self.reg_lists.contains_key(&v.0) => {
                    let i = self.to_i64(get(vals, *k)?)?;
                    let (p, n, _) = self.reg_lists[&v.0];
                    let pre = self.reg_count_check(*v, *k, vals)?;
                    let bytes = self.reg_bytes.contains(&v.0);
                    V::I(self.reg_bytes_if(bytes, |cg| cg.reg_index(p, n, i, pre))?)
                }
                Op::Index(v, k, el, borrow) => {
                    let b = self.boxed(get(vals, *v)?)?;
                    let ix = self.to_i64(get(vals, *k)?)?;
                    let below = self.ir_loops.below_vals.get(&k.0) == Some(&v.0) && matches!(el, El::I64 | El::F64 | El::U8 | El::Bool) && !self.ir_loops.held.contains(&v.0);
                    // (an index below a length the path has tested: no
                    // check of its own but the list's kind)
                    let known = matches!(el, El::I64 | El::F64 | El::U8 | El::Bool) && self.index_below_len(f, *v, *k);
                    let kinded = known && self.ir_kinded.contains(&v.0);
                    if matches!(el, El::I64 | El::F64 | El::U8 | El::Bool) && !self.ir_kinded.contains(&v.0) {
                        self.ir_kinded.push(v.0);
                    }
                    let bound = match self.ir_ranges0.get(&k.0) {
                        _ if known => crate::range::Bound::Proven { kinded },
                        // (a loop's counter below the list's length in its
                        // step, the list made before the loop: its kind
                        // checked there)
                        _ if below && let V::P(p, _) = get(vals, *v)? => self.loop_check(*v, p, 0, *el)?.map_or(crate::range::Bound::Proven { kinded: false }, crate::range::Bound::Pre),
                        // (a list made before the loop: checked there)
                        Some(&(lo, hi)) if lo >= 0 && hi < i64::MAX => match get(vals, *v)? {
                            // (the list itself, not a copy made here)
                            V::P(p, _) => self.loop_check(*v, p, hi, *el)?.map_or(crate::range::Bound::Max(hi), crate::range::Bound::Pre),
                            _ => crate::range::Bound::Max(hi),
                        },
                        // (the index of a counted loop, the list made
                        // before it: checked against its count there)
                        _ => match get(vals, *v)? {
                            // (a list only the loop holds: of i64, checked
                            // by the length it starts with)
                            V::P(..) if self.ir_loops.held.contains(&v.0) && matches!(el, El::I64 | El::F64) => self.reg_count_check(*v, *k, vals)?.map_or(crate::range::Bound::Unknown, crate::range::Bound::Pre),
                            V::P(p, _) => match self.count_check(*v, p, *k, *el, vals)? {
                                Some(ok) => crate::range::Bound::Pre(ok),
                                // (a list made before the loop: its header
                                // read there, the index checked against it
                                // here, no header read in the step)
                                None if matches!(el, El::I64 | El::F64 | El::U8 | El::Bool) && let Some((kind, len)) = self.loop_hdr(*v, p, i.dst)? => {
                                    let ok_k = self.kind_is(kind, *el)?;
                                    let ok_i = self.b.build_int_compare(inkwell::IntPredicate::ULT, ix, len, "").s()?;
                                    crate::range::Bound::Pre(self.b.build_and(ok_k, ok_i, "hdr_ok").s()?)
                                }
                                None => crate::range::Bound::Unknown,
                            },
                            _ => crate::range::Bound::Unknown,
                        },
                    };
                    let x = if matches!(el, El::Obj(_) | El::Str | El::Rows(_)) { self.handle_at(b, ix)? } else { self.index_fast(b, ix, bound, *el, ty)? };
                    // (the range of its numbers, for a dispatch on it)
                    if *el == El::I64
                        && let (V::I(n), Some(&r)) = (x, self.ir_elems.get(&v.0))
                    {
                        crate::dispatch::mark_range(inkwell::values::AsValueRef::as_value_ref(&n), r);
                    }
                    // a record kept in registers: read into them
                    if matches!(i.ty, mimic_ir::Ty::Agg(_)) {
                        self.as_ty(x, ty, "element")?
                    // a record or a row: borrowed from its list, or a
                    // reference of its own (the IR releases it at its last use)
                    } else if *borrow {
                        V::P(self.basic(x).into_pointer_value(), false)
                    } else if matches!(el, El::Obj(_) | El::Str | El::Rows(_)) {
                        let p = self.basic(x).into_pointer_value();
                        self.call_rt("mim_retain", &[p.into()])?;
                        V::P(p, true)
                    } else {
                        x
                    }
                }
                Op::Get(v, k) => {
                    if let Some(&l) = self.ir_loops.below.get(&(v.0, *k)) {
                        self.ir_loops.below_vals.insert(i.dst.0, l);
                    }
                    let base = get(vals, *v)?;
                    match base {
                        V::A(a, el) => self.elem_at(a, el, *k)?,
                        // (a loop's state of parts, values on the heap among
                        // them: borrowed)
                        V::R(rv, rt) => {
                            let parts = match (mimic_ir::parts(self.p, rt), rt) {
                                (Some(ps), _) => ps,
                                (None, Ty::Tup(t)) => mimic_check::types::tuple_elems(t),
                                _ => return Err("internal compiler error: IR value in registers".into()),
                            };
                            let x = self.b.build_extract_value(rv, *k, "").s()?;
                            self.val_of(x, parts[*k as usize], false)
                        }
                        _ => return Err("internal compiler error: IR part of a value not in registers".into()),
                    }
                }
                // a short list in registers at an index known only when
                // running: checked against its length, chosen by selects
                Op::GetAt(v, k) => {
                    let a = get(vals, *v)?;
                    let i = self.to_i64(get(vals, *k)?)?;
                    self.index_fixed(a, i)?
                }
                Op::SetAt(v, k, x) => {
                    let a = get(vals, *v)?;
                    let i = self.to_i64(get(vals, *k)?)?;
                    let x = get(vals, *x)?;
                    self.set_fixed(a, i, x)?
                }
                Op::Set(v, k, x) => {
                    let base = get(vals, *v)?;
                    let parts = mimic_ir::parts(self.p, ty).ok_or("internal compiler error: IR value in registers")?;
                    let nx = self.as_ty(get(vals, *x)?, parts[*k as usize], "part")?;
                    match base {
                        V::A(a, el) => V::A(self.b.build_insert_value(a, self.basic(nx), *k, "").s()?.into_array_value(), el),
                        V::R(rv, rt) => V::R(self.b.build_insert_value(rv, self.basic(nx), *k, "").s()?.into_struct_value(), rt),
                        _ => return Err("internal compiler error: IR part of a value not in registers".into()),
                    }
                }
            };
            Ok(v)
        }
    }

    /// What a region yields. (Every value the region owns ends where the
    /// ownership pass says: dropped, moved on, or yielded.)
    /// A list an elementwise map may write its result over: one it reads
    /// element `i` of (of the result's kind), made in this region and owned
    /// here, that nothing after the map reads (only its drop, if any: `main`
    /// keeps no drops). Whether it is held once is checked when running.
    /// Also a map the old path's engine computes from its syntax
    /// ([`ast_over`]): `xs ¨ (x => …)` not reading `xs` otherwise, or
    /// `⍳ (≢ xs) ¨ (i => …)` reading `xs` only at `xs[i]`.
    fn map_over(&self, r: &Region, at: &mimic_ir::Inst, t: &mimic_ir::Tree, el: El, vals: &[Option<V<'ctx>>]) -> Option<PointerValue<'ctx>> {
        fn leaves(t: &mimic_ir::Tree, el: El, out: &mut Vec<mimic_ir::Val>) -> bool {
            use mimic_ir::Tree as T;
            match t {
                T::Leaf(v, e) => {
                    if *e == el {
                        out.push(*v);
                    }
                    true
                }
                T::Scalar(_) | T::Int(_) | T::Float(_) | T::Iota(_) => true,
                T::Bin(_, a, b) => leaves(a, el, out) && leaves(b, el, out),
                T::Un(_, a) | T::Narrow(_, a) => leaves(a, el, out),
                T::Ast { .. } => false,
            }
        }
        if !matches!(el, El::I64 | El::F64 | El::F32 | El::I32 | El::Int(_) | El::U8) || !self.in_place_ok() {
            return None;
        }
        let mut cands = Vec::new();
        if let mimic_ir::Tree::Ast { expr, uses, lazies, .. } = t {
            // SAFETY: the syntax tree outlives the compile
            let e: &mimic_syntax::ast::Expr = unsafe { &**expr };
            let name = ast_over(e)?;
            // (a lazy let may read the list under its own name)
            if !lazies.is_empty() {
                return None;
            }
            // (decided on the IR value, not the name: `let b = a`, or one
            // list handed to a helper as two parameters, is one value under
            // two names, held once; read under the other name, it would be
            // read after it was written over)
            cands.extend(uses.iter().filter(|(n, v, ty)| *n == name && matches!(ty, mimic_ir::Ty::List(Ty::Arr(e2, _)) if *e2 == el) && uses.iter().all(|(m, w, _)| m == n || w != v)).map(|u| u.1));
        } else if !leaves(t, el, &mut cands) {
            return None;
        }
        let pos = r.insts.iter().position(|x| std::ptr::eq(x, at))?;
        cands.into_iter().find_map(|v| {
            let Some(Some(V::P(p, true))) = vals.get(v.0 as usize) else { return None };
            let made_here = r.insts[..pos].iter().any(|x| x.dst == v);
            let unread_after = r.result != Some(v)
                && r.insts[pos + 1..].iter().all(|x| matches!(x.op, Op::Drop(d) if d == v) || (!x.op.operands().contains(&v) && !x.op.regions().iter().any(|g| g.mentions(v))));
            (made_here && unread_after && !self.reg_lists.contains_key(&v.0)).then_some(*p)
        })
    }

    fn ir_region_end(&self, r: &Region, vals: &[Option<V<'ctx>>]) -> R<V<'ctx>> {
        match r.result {
            Some(v) => vals[v.0 as usize].ok_or_else(|| format!("internal compiler error: IR value {v} has no LLVM value")),
            None => Ok(self.null()),
        }
    }

    /// `{ r with … }` on the owned record `cur`: used as it is when held
    /// once (one load, one compare: the common case once the IR moves it),
    /// else copied; then each field written directly (a number raw, any
    /// other value with a reference of its own, the old one released).
    /// `changes`: list fields changed from their old value, after the
    /// others: taken out of the record (held once by then), changed, stored
    /// back; a list still shared is seen as shared (and copied).
    /// Whether the owned value `v` (at `p`) is held once: its count read,
    /// or the test already made on this path ([`Cg::rc_once`]).
    fn rc_is_one(&mut self, v: u32, p: PointerValue<'ctx>) -> R<inkwell::values::IntValue<'ctx>> {
        if let Some(o) = self.rc_once.iter().rev().find(|o| o.0 == v) {
            return Ok(o.1);
        }
        let i64t = self.ctx.i64_type();
        let rc = self.b.build_load(i64t, p, "rc").s()?;
        inkwell::values::BasicValue::as_instruction_value(&rc).unwrap().set_atomic_ordering(inkwell::AtomicOrdering::Acquire).map_err(|e| e.to_string())?;
        let one = self.b.build_int_compare(inkwell::IntPredicate::EQ, rc.into_int_value(), i64t.const_int(1, false), "").s()?;
        self.rc_once.push((v, one));
        Ok(one)
    }

    /// `seen`: whether the base is held once, tested already on this path.
    fn ir_with(&mut self, tid: usize, var: Option<usize>, cur: V<'ctx>, news: Vec<(usize, V<'ctx>)>, changes: Vec<(usize, Vec<Ch<'ctx>>)>, seen: Option<inkwell::values::IntValue<'ctx>>) -> R<V<'ctx>> {
        let i64t = self.ctx.i64_type();
        let V::P(p0, _) = cur else { return Err("internal compiler error: `with` on a value not on the heap".into()) };
        if !self.in_place_ok() {
            let mut cur = cur;
            for (k, x) in news {
                let v = self.boxed(x)?;
                cur = self.call_rt_ptr("mim_obj_with", &[self.basic(cur).into(), i64t.const_int(k as u64, false).into(), self.basic(v).into()])?;
                self.drop_tmp(v)?;
            }
            for (k, steps) in changes {
                // (the old list, a reference of its own: so changed on a copy)
                let V::P(c, _) = cur else { unreachable!() };
                let fp = self.slot_ptr(c, k)?;
                let mut list = self.b.build_load(self.ptr, fp, "old").s()?.into_pointer_value();
                self.call_rt("mim_retain", &[list.into()])?;
                for st in steps {
                    list = self.ir_change(list, st)?;
                }
                cur = self.call_rt_ptr("mim_obj_with", &[self.basic(cur).into(), i64t.const_int(k as u64, false).into(), list.into()])?;
                self.release(list)?;
            }
            return Ok(cur);
        }
        let one = match seen {
            Some(one) => one,
            None => {
                let rc = self.b.build_load(i64t, p0, "rc").s()?;
                inkwell::values::BasicValue::as_instruction_value(&rc).unwrap().set_atomic_ordering(inkwell::AtomicOrdering::Acquire).map_err(|e| e.to_string())?;
                self.b.build_int_compare(inkwell::IntPredicate::EQ, rc.into_int_value(), i64t.const_int(1, false), "").s()?
            }
        };
        let fun = self.cur_fn.ok_or("internal compiler error: `with` outside a function")?;
        let pre = self.b.get_insert_block().unwrap();
        let copy_bb = self.ctx.append_basic_block(fun, "with_copy");
        let go_bb = self.ctx.append_basic_block(fun, "with_go");
        self.b.build_conditional_branch(one, go_bb, copy_bb).s()?;
        self.b.position_at_end(copy_bb);
        let V::P(copied, _) = self.call_rt_ptr("mim_obj_unique", &[p0.into()])? else { unreachable!() };
        let copy_end = self.b.get_insert_block().unwrap();
        self.b.build_unconditional_branch(go_bb).s()?;
        self.b.position_at_end(go_bb);
        let phi = self.b.build_phi(self.ptr, "rec").s()?;
        phi.add_incoming(&[(&p0, pre), (&copied, copy_end)]);
        let rec = phi.as_basic_value().into_pointer_value();
        for (k, v) in news {
            let fp = self.slot_ptr(rec, k)?;
            if let Some(el) = self.raw_field(tid, var, k) {
                self.store_raw(fp, v, el)?;
                continue;
            }
            let v = self.own(self.boxed(v)?)?;
            let old = self.b.build_load(self.ptr, fp, "old").s()?.into_pointer_value();
            self.b.build_store(fp, self.basic(v)).s()?;
            self.release(old)?;
        }
        for (k, steps) in changes {
            let fp = self.slot_ptr(rec, k)?;
            let mut list = self.b.build_load(self.ptr, fp, "taken").s()?.into_pointer_value();
            self.b.build_store(fp, self.ptr.const_null()).s()?;
            for st in steps {
                list = self.ir_change(list, st)?;
            }
            self.b.build_store(fp, list).s()?;
        }
        Ok(V::P(rec, true))
    }

    /// `xs[i] = put(xs[i], j, x)` (push, a concat of numbers in registers)
    /// of a list of lists of i64 handed over (`mimic_ir::row_changes`; `i`
    /// the change, `l` the list, `at` the index, `d` the put back). When the
    /// list is held once, its row is taken out of it (the slot left empty),
    /// changed (in place when held once itself, else on a copy that
    /// releases it) and stored back: no list made, no reference counted.
    /// Else the row, a reference of its own, is changed (so copied) and put
    /// into the list by the runtime, which copies the list. Gives the
    /// change's value (read by nothing: the put back gives the list, and
    /// the change's drop is left out, the list holding the row).
    fn row_change(&mut self, i: &mimic_ir::Inst, l: mimic_ir::Val, at: mimic_ir::Val, d: mimic_ir::Val, vals: &mut [Option<V<'ctx>>]) -> R<V<'ctx>> {
        let get = |vals: &[Option<V<'ctx>>], v: mimic_ir::Val| vals[v.0 as usize].ok_or_else(|| format!("internal compiler error: IR value {v} has no LLVM value"));
        let ch = match &i.op {
            Op::Put { index, value, .. } => Ch::Put(self.to_i64(get(vals, *index)?)?, self.to_i64(get(vals, *value)?)?),
            Op::Push { value, .. } => Ch::Push(self.to_i64(get(vals, *value)?)?),
            Op::Concat { value, .. } => {
                let V::A(a, El::I64) = get(vals, *value)? else { return Err("internal compiler error: a row's concat not of numbers in registers".into()) };
                let mut xs = Vec::new();
                for k in 0..a.get_type().len() {
                    xs.push(self.to_i64(self.elem_at(a, El::I64, k)?)?);
                }
                Ch::Append(xs)
            }
            _ => return Err("internal compiler error: a row change not a put, push or concat".into()),
        };
        let (i32t, i64t) = (self.ctx.i32_type(), self.ctx.i64_type());
        let p = self.list_arg(get(vals, l)?, true)?;
        let ix = self.to_i64(get(vals, at)?)?;
        let once = self.held_once(p)?;
        let kind = self.list_header_kind(p)?;
        let refs = self.b.build_int_compare(inkwell::IntPredicate::EQ, kind, i64t.const_int(self.list_kind(4), false), "").s()?; // MIM_BOXED, rank 1
        let len = self.b.build_load(i64t, self.b.build_struct_gep(self.val_ty(), p, 3, "").s()?, "len").s()?;
        self.tbaa(len, "header")?;
        let inside = self.b.build_int_compare(inkwell::IntPredicate::ULT, ix, len.into_int_value(), "").s()?;
        let ok = self.b.build_and(self.b.build_and(once, refs, "").s()?, inside, "").s()?;
        let fun = self.cur_fn.ok_or("internal compiler error: a row change outside a function")?;
        let (take_bb, copy_bb, done) = (self.ctx.append_basic_block(fun, "row_take"), self.ctx.append_basic_block(fun, "row_copy"), self.ctx.append_basic_block(fun, "row_done"));
        self.b.build_conditional_branch(ok, take_bb, copy_bb).s()?;
        let slot = |cg: &Self| -> R<PointerValue<'ctx>> {
            let data = unsafe { cg.b.build_in_bounds_gep(cg.val_ty(), p, &[i32t.const_int(1, false)], "rows").s()? };
            Ok(unsafe { cg.b.build_in_bounds_gep(cg.ptr, data, &[ix], "").s()? })
        };
        // held once: taken out, changed, stored back
        self.b.position_at_end(take_bb);
        let sp = slot(self)?;
        let row = self.b.build_load(self.ptr, sp, "row").s()?;
        self.tbaa(row, "handle")?;
        let st = self.b.build_store(sp, self.ptr.const_null()).s()?;
        self.tbaa(st, "handle")?;
        let changed = self.ir_change(row.into_pointer_value(), ch.clone())?;
        let st = self.b.build_store(sp, changed).s()?;
        self.tbaa(st, "handle")?;
        let take_end = self.b.get_insert_block().unwrap();
        self.b.build_unconditional_branch(done).s()?;
        // shared: the row (a reference of its own) changed on a copy, put in
        self.b.position_at_end(copy_bb);
        let sp = slot(self)?;
        let row = self.b.build_load(self.ptr, sp, "row").s()?.into_pointer_value();
        self.call_rt("mim_retain", &[row.into()])?;
        let changed = self.ir_change(row, ch)?;
        let pf = self.module.get_function("mim_put_handle_own").unwrap_or_else(|| self.module.add_function("mim_put_handle_own", self.ptr.fn_type(&[self.ptr.into(), i64t.into(), self.ptr.into()], false), Some(inkwell::module::Linkage::External)));
        let nl = self.b.build_call(pf, &[p.into(), ix.into(), changed.into()], "").s()?.try_as_basic_value().basic().unwrap().into_pointer_value();
        let copy_end = self.b.get_insert_block().unwrap();
        self.b.build_unconditional_branch(done).s()?;
        self.b.position_at_end(done);
        let phi = self.b.build_phi(self.ptr, "rows").s()?;
        phi.add_incoming(&[(&p, take_end), (&nl, copy_end)]);
        let out = phi.as_basic_value().into_pointer_value();
        self.ir_rows.insert(d.0, RowCh::Back(V::P(out, true)));
        self.ir_rows.insert(i.dst.0, RowCh::Kept);
        Ok(V::P(out, false))
    }

    /// A list handed to put/push (which take it): as it is when moved
    /// there, else a reference of its own.
    /// Element `i` of a list of records, texts or lists (lent): its
    /// index checked against the length (out of range stops the program,
    /// as any index does).
    /// Bytes `xs` (each already checked to be one) stored from `data[at]`
    /// on, eight, four or two at a time where they fill a word: each word
    /// the bytes shifted into their places and or-ed, stored once (a
    /// binary's fields, `⟪len: 16, id: 32⟫`, written as C's `put16` and
    /// `put32` write them; LLVM sees a field's bytes as its byte swap).
    fn store_bytes(&mut self, data: PointerValue<'ctx>, at: IntValue<'ctx>, xs: &[IntValue<'ctx>]) -> R<IntValue<'ctx>> {
        let i64t = self.ctx.i64_type();
        let i8t = self.ctx.i8_type();
        let big = self.module.get_data_layout().as_str().to_bytes().first() == Some(&b'E');
        let mut at = at;
        let mut k = 0;
        while k < xs.len() {
            let w = [8usize, 4, 2, 1].into_iter().find(|w| *w <= xs.len() - k).unwrap_or(1);
            let ptr = unsafe { self.b.build_in_bounds_gep(i8t, data, &[at], "").s()? };
            let st = if w == 1 {
                self.b.build_store(ptr, self.b.build_int_truncate(xs[k], i8t, "").s()?).s()?
            } else {
                let wt = match w {
                    2 => self.ctx.i16_type(),
                    4 => self.ctx.i32_type(),
                    _ => self.ctx.i64_type(),
                };
                let mut word = wt.const_zero();
                for j in 0..w {
                    let byte = self.b.build_int_truncate(xs[k + j], i8t, "").s()?;
                    let byte = self.b.build_int_z_extend(byte, wt, "").s()?;
                    // (the byte at the lowest address: the word's low byte on
                    // a little-endian machine, its high byte on a big-endian one)
                    let place = if big { w - 1 - j } else { j };
                    let byte = if place == 0 { byte } else { self.b.build_left_shift(byte, wt.const_int(8 * place as u64, false), "").s()? };
                    word = self.b.build_or(word, byte, "").s()?;
                }
                self.b.build_store(ptr, word).s()?
            };
            st.set_alignment(1).map_err(|e| e.to_string())?;
            self.tbaa(st, "elem")?;
            at = self.b.build_int_add(at, i64t.const_int(w as u64, false), "").s()?;
            k += w;
        }
        Ok(at)
    }

    fn handle_at(&mut self, l: V<'ctx>, i: IntValue<'ctx>) -> R<V<'ctx>> {
        let i64t = self.ctx.i64_type();
        let p = self.basic(l).into_pointer_value();
        let len = self.b.build_load(i64t, self.b.build_struct_gep(self.val_ty(), p, 3, "").s()?, "len").s()?.into_int_value();
        let ok = self.b.build_int_compare(inkwell::IntPredicate::ULT, i, len, "").s()?;
        let f = self.cur_fn.ok_or("internal compiler error: an element read outside a function")?;
        let (bad, good) = (self.ctx.append_basic_block(f, "elem_out"), self.ctx.append_basic_block(f, "elem"));
        self.b.build_conditional_branch(ok, good, bad).s()?;
        self.b.position_at_end(bad);
        self.call_rt("mim_index_fail", &[p.into(), i.into()])?;
        self.b.build_unreachable().s()?;
        self.b.position_at_end(good);
        let data = unsafe { self.b.build_in_bounds_gep(self.val_ty(), p, &[self.ctx.i32_type().const_int(1, false)], "data").s()? };
        let ep = unsafe { self.b.build_in_bounds_gep(self.ptr, data, &[i], "").s()? };
        let x = self.b.build_load(self.ptr, ep, "elem").s()?;
        self.tbaa(x, "handle")?;
        Ok(V::P(x.into_pointer_value(), false))
    }

    /// `put(xs, i, r)` of a record in registers whose fields are all
    /// numbers, `xs` handed over: when the list is held once and its element
    /// `i` is a record of that type held once, `r`'s fields are written over
    /// that record's (`xs[i] = { xs[i] with balance: … }`: a record made and
    /// one freed each update); else as before, `r` put on the heap and in.
    /// None (nothing emitted) when the record has a field not a number.
    fn put_over(&mut self, l: V<'ctx>, ix: IntValue<'ctx>, r: inkwell::values::StructValue<'ctx>, t: Ty) -> R<Option<PointerValue<'ctx>>> {
        let Ty::Obj(id) = t else { return Ok(None) };
        let tid = mimic_check::types::obj_tid(id);
        let Some(fs) = self.flat(t) else { return Ok(None) };
        let raws: Vec<El> = match (0..fs.len()).map(|k| self.raw_field(tid, None, k)).collect::<Option<Vec<_>>>() {
            Some(v) if !v.is_empty() && self.in_place_ok() => v,
            _ => return Ok(None),
        };
        let l = self.list_arg(l, true)?;
        let (i32t, i64t) = (self.ctx.i32_type(), self.ctx.i64_type());
        let hdr = self.ctx.struct_type(&[i64t.into(), i32t.into(), i32t.into(), i64t.into(), self.ptr.into()], false);
        let f = self.cur_fn.unwrap();
        let elem_bb = self.ctx.append_basic_block(f, "over_elem");
        let rec_bb = self.ctx.append_basic_block(f, "over_rec");
        let fast = self.ctx.append_basic_block(f, "over_write");
        let slow = self.ctx.append_basic_block(f, "over_new");
        let done = self.ctx.append_basic_block(f, "over_done");
        let get = |cg: &Self, p: PointerValue<'ctx>, k: u32, ty: inkwell::types::BasicTypeEnum<'ctx>, tag: &str| -> R<BasicValueEnum<'ctx>> {
            let fp = cg.b.build_struct_gep(hdr, p, k, "").s()?;
            let v = cg.b.build_load(ty, fp, "").s()?;
            if k == 0 {
                inkwell::values::BasicValue::as_instruction_value(&v).unwrap().set_atomic_ordering(inkwell::AtomicOrdering::Acquire).map_err(|e| e.to_string())?;
            } else {
                cg.tbaa(v, tag)?;
            }
            Ok(v)
        };
        // the list: held once, a list of handles, i in it
        let rc = get(self, l, 0, i64t.into(), "header")?.into_int_value();
        let dt = get(self, l, 1, i32t.into(), "header")?.into_int_value();
        let rank = get(self, l, 2, i32t.into(), "header")?.into_int_value();
        let len = get(self, l, 3, i64t.into(), "header")?.into_int_value();
        let ok = self.b.build_and(
            self.b.build_and(self.b.build_int_compare(inkwell::IntPredicate::EQ, rc, i64t.const_int(1, false), "").s()?, self.b.build_int_compare(inkwell::IntPredicate::EQ, dt, i32t.const_int(4, false), "").s()?, "").s()?, // MIM_BOXED
            self.b.build_and(self.b.build_int_compare(inkwell::IntPredicate::EQ, rank, i32t.const_int(1, false), "").s()?, self.b.build_int_compare(inkwell::IntPredicate::ULT, ix, len, "").s()?, "").s()?,
            "",
        ).s()?;
        self.b.build_conditional_branch(ok, elem_bb, slow).s()?;
        // its element: a record of this type, held once
        self.b.position_at_end(elem_bb);
        let data = unsafe { self.b.build_in_bounds_gep(self.val_ty(), l, &[i32t.const_int(1, false)], "data").s()? };
        let sp = unsafe { self.b.build_in_bounds_gep(self.ptr, data, &[ix], "").s()? };
        let old = self.b.build_load(self.ptr, sp, "old").s()?;
        self.tbaa(old, "handle")?;
        let old = old.into_pointer_value();
        let nn = self.b.build_is_not_null(old, "").s()?;
        self.b.build_conditional_branch(nn, rec_bb, slow).s()?;
        self.b.position_at_end(rec_bb);
        let orc = get(self, old, 0, i64t.into(), "header")?.into_int_value();
        let odt = get(self, old, 1, i32t.into(), "header")?.into_int_value();
        let orank = get(self, old, 2, i32t.into(), "header")?.into_int_value();
        let od = get(self, old, 4, self.ptr.into(), "header")?.into_pointer_value();
        let d = self.desc(tid, None);
        let same = self.b.build_and(
            self.b.build_and(self.b.build_int_compare(inkwell::IntPredicate::EQ, orc, i64t.const_int(1, false), "").s()?, self.b.build_int_compare(inkwell::IntPredicate::EQ, odt, i32t.const_int(5, false), "").s()?, "").s()?, // MIM_OBJ
            self.b.build_and(self.b.build_int_compare(inkwell::IntPredicate::EQ, orank, i32t.const_zero(), "").s()?, self.b.build_int_compare(inkwell::IntPredicate::EQ, od, d, "").s()?, "").s()?,
            "",
        ).s()?;
        self.b.build_conditional_branch(same, fast, slow).s()?;
        // written over
        self.b.position_at_end(fast);
        for (k, el) in raws.iter().enumerate() {
            let x = self.b.build_extract_value(r, k as u32, "").s()?;
            let x = self.val_of(x, fs[k], false);
            let fp = self.slot_ptr(old, k)?;
            self.store_raw(fp, x, *el)?;
        }
        let fast_end = self.b.get_insert_block().unwrap();
        self.b.build_unconditional_branch(done).s()?;
        // a new record, put in
        self.b.position_at_end(slow);
        let V::P(x, _) = self.boxed(V::R(r, t))? else { return Err("internal compiler error: a record put on the heap".into()) };
        let pf = self.module.get_function("mim_put_handle_own").unwrap_or_else(|| self.module.add_function("mim_put_handle_own", self.ptr.fn_type(&[self.ptr.into(), i64t.into(), self.ptr.into()], false), Some(inkwell::module::Linkage::External)));
        let nl = self.b.build_call(pf, &[l.into(), ix.into(), x.into()], "").s()?.try_as_basic_value().basic().unwrap().into_pointer_value();
        let slow_end = self.b.get_insert_block().unwrap();
        self.b.build_unconditional_branch(done).s()?;
        self.b.position_at_end(done);
        let phi = self.b.build_phi(self.ptr, "put_over").s()?;
        phi.add_incoming(&[(&l, fast_end), (&nl, slow_end)]);
        Ok(Some(phi.as_basic_value().into_pointer_value()))
    }

    fn list_arg(&mut self, l: V<'ctx>, moved: bool) -> R<PointerValue<'ctx>> {
        let l = match l {
            V::P(p, true) if !moved => V::P(p, false),
            x => x,
        };
        let V::P(p, _) = self.own(self.boxed(l)?)? else { return Err("internal compiler error: put/push of a value not on the heap".into()) };
        Ok(p)
    }

    /// A list the IR reads without taking a reference.
    fn borrowed_list(&mut self, l: V<'ctx>) -> R<PointerValue<'ctx>> {
        let V::P(p, _) = self.boxed(l)? else { return Err("internal compiler error: put/push of a value not on the heap".into()) };
        Ok(p)
    }

    /// A runtime function on lists of i64 (a list, then i64s) giving a new
    /// list: declared on first use.
    pub(crate) fn rt_list_fn(&mut self, name: &str, args: &[inkwell::values::BasicMetadataValueEnum<'ctx>]) -> R<PointerValue<'ctx>> {
        let i64t = self.ctx.i64_type();
        let f = self.module.get_function(name).unwrap_or_else(|| {
            let mut ps: Vec<inkwell::types::BasicMetadataTypeEnum> = vec![self.ptr.into()];
            ps.extend(std::iter::repeat_n(inkwell::types::BasicMetadataTypeEnum::from(i64t), args.len() - 1));
            self.module.add_function(name, self.ptr.fn_type(&ps, false), Some(inkwell::module::Linkage::External))
        });
        Ok(self.b.build_call(f, args, "").s()?.try_as_basic_value().basic().unwrap().into_pointer_value())
    }

    /// The runtime's `name(list, [i,] x)` of a list of f64 and a float.
    fn rt_f64_fn(&mut self, name: &str, list: PointerValue<'ctx>, i: Option<IntValue<'ctx>>, x: inkwell::values::FloatValue<'ctx>) -> R<PointerValue<'ctx>> {
        let (i64t, f64t) = (self.ctx.i64_type(), self.ctx.f64_type());
        let f = self.module.get_function(name).unwrap_or_else(|| {
            let ps: Vec<inkwell::types::BasicMetadataTypeEnum> = if i.is_some() { vec![self.ptr.into(), i64t.into(), f64t.into()] } else { vec![self.ptr.into(), f64t.into()] };
            self.module.add_function(name, self.ptr.fn_type(&ps, false), Some(inkwell::module::Linkage::External))
        });
        let args: Vec<inkwell::values::BasicMetadataValueEnum> = match i {
            Some(i) => vec![list.into(), i.into(), x.into()],
            None => vec![list.into(), x.into()],
        };
        Ok(self.b.build_call(f, &args, "").s()?.try_as_basic_value().basic().unwrap().into_pointer_value())
    }

    /// One change of the owned list of i64 `list` (taken): the list it gives.
    fn ir_change(&mut self, list: PointerValue<'ctx>, c: Ch<'ctx>) -> R<PointerValue<'ctx>> {
        let i64t = self.ctx.i64_type();
        match c {
            Ch::AppendU8(xs, n) => self.append_u8_inline(list, &xs, n),
            Ch::Put(i, x) => self.put_i64_inline(list, i, x),
            Ch::PutU8(i, x) => self.put_u8_inline(list, i, x),
            Ch::PushU8(x) => self.append_u8_inline(list, &[x], None),
            Ch::PutF64(i, x) => self.put_num_inline_or(list, i, x.into(), El::F64, &mut |cg| cg.rt_f64_fn("mim_put_f64_own", list, Some(i), x)),
            Ch::PushF64(x) => self.append_num_inline(list, &[x.into()], El::F64, &mut |cg| cg.rt_f64_fn("mim_push_f64_own", list, None, x)),
            Ch::Push(x) => self.append_i64_inline(list, &[x], &mut |cg| {
                let f = cg.module.get_function("mim_push_i64_own").unwrap_or_else(|| cg.module.add_function("mim_push_i64_own", cg.ptr.fn_type(&[cg.ptr.into(), i64t.into()], false), Some(inkwell::module::Linkage::External)));
                Ok(cg.b.build_call(f, &[list.into(), x.into()], "").s()?.try_as_basic_value().basic().unwrap().into_pointer_value())
            }),
            Ch::Append(xs) => self.append_i64_inline(list, &xs, &mut |cg| {
                let f = cg.module.get_function("mim_push_i64_own").unwrap_or_else(|| cg.module.add_function("mim_push_i64_own", cg.ptr.fn_type(&[cg.ptr.into(), i64t.into()], false), Some(inkwell::module::Linkage::External)));
                let mut l = list;
                for x in &xs {
                    l = cg.b.build_call(f, &[l.into(), (*x).into()], "").s()?.try_as_basic_value().basic().unwrap().into_pointer_value();
                }
                Ok(l)
            }),
            Ch::Short(xs, n) => {
                let xs: Vec<BasicValueEnum<'ctx>> = xs.iter().map(|x| (*x).into()).collect();
                let tmp = self.short_tmp(&xs)?;
                self.append_num_inline_n(list, &xs, Some(n), El::I64, &mut |cg| cg.concat_i64_own(list, tmp, n))
            }
            Ch::Fill(x, n) => {
                let f = self.module.get_function("mim_fill_i64_own").unwrap_or_else(|| self.module.add_function("mim_fill_i64_own", self.ptr.fn_type(&[self.ptr.into(), i64t.into(), i64t.into()], false), Some(inkwell::module::Linkage::External)));
                Ok(self.b.build_call(f, &[list.into(), x.into(), n.into()], "").s()?.try_as_basic_value().basic().unwrap().into_pointer_value())
            }
            Ch::Concat(ys, bytes) => {
                // an empty list of one dimension (`flush` when no run ends:
                // the one immortal `[]`): the list as it is, no call
                let i32t = self.ctx.i32_type();
                let hdr = self.ctx.struct_type(&[i64t.into(), i32t.into(), i32t.into(), i64t.into(), self.ptr.into()], false);
                let rank = self.b.build_load(i32t, self.b.build_struct_gep(hdr, ys, 2, "").s()?, "rank").s()?.into_int_value();
                let n = self.b.build_load(i64t, self.b.build_struct_gep(hdr, ys, 3, "").s()?, "len").s()?.into_int_value();
                let none = self.b.build_and(
                    self.b.build_int_compare(inkwell::IntPredicate::EQ, rank, i32t.const_int(1, false), "").s()?,
                    self.b.build_int_compare(inkwell::IntPredicate::EQ, n, i64t.const_zero(), "").s()?,
                    "",
                ).s()?;
                let fun = self.cur_fn.ok_or("internal compiler error: concat outside a function")?;
                let before = self.b.get_insert_block().ok_or("internal compiler error: no block")?;
                let call = self.ctx.append_basic_block(fun, "concat_call");
                let join = self.ctx.append_basic_block(fun, "concat_join");
                self.b.build_conditional_branch(none, join, call).s()?;
                self.b.position_at_end(call);
                // 1 … 4 numbers onto a list held once with room for them
                // (qoi's bytes of a pixel, twice a pixel): copied here, no
                // call; anything else is mim_std_concat_own's
                let lrc = self.b.build_load(i64t, self.b.build_struct_gep(hdr, list, 0, "").s()?, "rc").s()?;
                inkwell::values::BasicValue::as_instruction_value(&lrc).unwrap().set_atomic_ordering(inkwell::AtomicOrdering::Acquire).map_err(|e| e.to_string())?;
                let ldt = self.b.build_load(i32t, self.b.build_struct_gep(hdr, list, 1, "").s()?, "dtype").s()?;
                self.tbaa(ldt, "header")?;
                let lrank = self.b.build_load(i32t, self.b.build_struct_gep(hdr, list, 2, "").s()?, "rank").s()?;
                self.tbaa(lrank, "header")?;
                let ydt = self.b.build_load(i32t, self.b.build_struct_gep(hdr, ys, 1, "").s()?, "dtype").s()?;
                self.tbaa(ydt, "header")?;
                let lenp = self.b.build_struct_gep(hdr, list, 3, "").s()?;
                let len = self.b.build_load(i64t, lenp, "len").s()?;
                self.tbaa(len, "header")?;
                let len = len.into_int_value();
                let desc = self.b.build_load(self.ptr, self.b.build_struct_gep(hdr, list, 4, "").s()?, "room").s()?.into_pointer_value();
                let desc = self.b.build_ptr_to_int(desc, i64t, "").s()?;
                // (of bytes: one each and the 0 after them, as reg_need)
                let room = self.reg_bytes_if(bytes, |cg| cg.room_of(desc, len))?;
                let total = self.b.build_int_add(len, n, "").s()?;
                let need = self.reg_bytes_if(bytes, |cg| cg.reg_need(total))?;
                let dt = if bytes { crate::fuse::dtype_of(El::U8) as u64 } else { 0 };
                let eq32 = |cg: &Self, v: inkwell::values::BasicValueEnum<'ctx>, k: u64| cg.b.build_int_compare(inkwell::IntPredicate::EQ, v.into_int_value(), i32t.const_int(k, false), "");
                let conds = [
                    self.b.build_int_compare(inkwell::IntPredicate::EQ, lrc.into_int_value(), i64t.const_int(1, false), "").s()?,
                    eq32(self, ldt, dt).s()?,
                    eq32(self, lrank, 1).s()?,
                    eq32(self, ydt, dt).s()?,
                    self.b.build_int_compare(inkwell::IntPredicate::EQ, rank, i32t.const_int(1, false), "").s()?,
                    self.b.build_int_compare(inkwell::IntPredicate::NE, list, ys, "").s()?,
                                        self.b.build_int_compare(inkwell::IntPredicate::ULE, need, room, "").s()?,
                ];
                let mut ok = conds[0];
                for c in &conds[1..] {
                    ok = self.b.build_and(ok, *c, "").s()?;
                }
                let copy = self.ctx.append_basic_block(fun, "concat_copy");
                let slow = self.ctx.append_basic_block(fun, "concat_slow");
                self.b.build_conditional_branch(ok, copy, slow).s()?;
                self.b.position_at_end(copy);
                let data = unsafe { self.b.build_in_bounds_gep(self.val_ty(), list, &[i32t.const_int(1, false)], "data").s()? };
                let ydata = unsafe { self.b.build_in_bounds_gep(self.val_ty(), ys, &[i32t.const_int(1, false)], "ydata").s()? };
                // (straight copies of 1 … 4 numbers, by a switch on the
                // count: a loop here was made a call of memcpy by LLVM)
                let copied = self.ctx.append_basic_block(fun, "concat_copied");
                let cases: Vec<_> = (1..=4u64).map(|m| (m, self.ctx.append_basic_block(fun, "concat_n"))).collect();
                let sw: Vec<_> = cases.iter().map(|(m, bb)| (i64t.const_int(*m, false), *bb)).collect();
                self.b.build_switch(n, slow, &sw).s()?;
                let et = if bytes { self.ctx.i8_type() } else { i64t };
                for (m, bb) in &cases {
                    self.b.position_at_end(*bb);
                    for k in 0..*m {
                        let kv = i64t.const_int(k, false);
                        let x = self.b.build_load(et, unsafe { self.b.build_in_bounds_gep(et, ydata, &[kv], "").s()? }, "").s()?;
                        self.tbaa(x, "elem")?;
                        let at = self.b.build_int_add(len, kv, "").s()?;
                        let st = self.b.build_store(unsafe { self.b.build_in_bounds_gep(et, data, &[at], "").s()? }, x).s()?;
                        self.tbaa(st, "elem")?;
                    }
                    self.reg_bytes_if(bytes, |cg| cg.reg_end_zero(data, total))?;
                    self.b.build_unconditional_branch(copied).s()?;
                }
                self.b.position_at_end(copied);
                let st = self.b.build_store(lenp, total).s()?;
                self.tbaa(st, "header")?;
                self.b.build_unconditional_branch(join).s()?;
                self.b.position_at_end(slow);
                let f = self.module.get_function("mim_std_concat_own").unwrap_or_else(|| self.module.add_function("mim_std_concat_own", self.ptr.fn_type(&[self.ptr.into(), self.ptr.into()], false), Some(inkwell::module::Linkage::External)));
                let r = self.b.build_call(f, &[list.into(), ys.into()], "").s()?.try_as_basic_value().basic().unwrap().into_pointer_value();
                let after = self.b.get_insert_block().ok_or("internal compiler error: no block")?;
                self.b.build_unconditional_branch(join).s()?;
                self.b.position_at_end(join);
                let phi = self.b.build_phi(self.ptr, "concat").s()?;
                phi.add_incoming(&[(&list, before), (&list, copied), (&r, after)]);
                Ok(phi.as_basic_value().into_pointer_value())
            }
        }
    }

    /// `put(xs, i, x)` on the owned list `xs`: held once, of i64, one
    /// dimension and `i` in range, the number is stored in place here;
    /// anything else is mim_put_i64_own's (which copies, converts or stops
    /// with the message).
    fn put_i64_inline(&mut self, list: PointerValue<'ctx>, i: IntValue<'ctx>, x: IntValue<'ctx>) -> R<PointerValue<'ctx>> {
        let i64t = self.ctx.i64_type();
        self.put_i64_inline_or(list, i, x, &mut |cg| {
            let rf = cg.module.get_function("mim_put_i64_own").unwrap_or_else(|| cg.module.add_function("mim_put_i64_own", cg.ptr.fn_type(&[cg.ptr.into(), i64t.into(), i64t.into()], false), Some(inkwell::module::Linkage::External)));
            Ok(cg.b.build_call(rf, &[list.into(), i.into(), x.into()], "").s()?.try_as_basic_value().basic().unwrap().into_pointer_value())
        })
    }

    /// `put(xs, i, x)` on the owned list of bytes `xs`: held once, of one
    /// dimension, `i` inside it and `x` a byte, the byte stored here;
    /// anything else is the runtime's mim_put_u8_own (a copy, or the
    /// message that a byte is 0 to 255).
    fn put_u8_inline(&mut self, list: PointerValue<'ctx>, i: IntValue<'ctx>, x: IntValue<'ctx>) -> R<PointerValue<'ctx>> {
        let i64t = self.ctx.i64_type();
        let i32t = self.ctx.i32_type();
        let hdr = self.ctx.struct_type(&[i64t.into(), i32t.into(), i32t.into(), i64t.into(), self.ptr.into()], false);
        let rc = self.b.build_load(i64t, self.b.build_struct_gep(hdr, list, 0, "").s()?, "rc").s()?;
        inkwell::values::BasicValue::as_instruction_value(&rc).unwrap().set_atomic_ordering(inkwell::AtomicOrdering::Acquire).map_err(|e| e.to_string())?;
        let dtype = self.b.build_load(i32t, self.b.build_struct_gep(hdr, list, 1, "").s()?, "dtype").s()?;
        self.tbaa(dtype, "header")?;
        let rank = self.b.build_load(i32t, self.b.build_struct_gep(hdr, list, 2, "").s()?, "rank").s()?;
        self.tbaa(rank, "header")?;
        let len = self.b.build_load(i64t, self.b.build_struct_gep(hdr, list, 3, "").s()?, "len").s()?;
        self.tbaa(len, "header")?;
        let once = self.b.build_int_compare(inkwell::IntPredicate::EQ, rc.into_int_value(), i64t.const_int(1, false), "").s()?;
        let u8s = self.b.build_int_compare(inkwell::IntPredicate::EQ, dtype.into_int_value(), i32t.const_int(crate::fuse::dtype_of(El::U8) as u64, false), "").s()?;
        let flat = self.b.build_int_compare(inkwell::IntPredicate::EQ, rank.into_int_value(), i32t.const_int(1, false), "").s()?;
        let inside = self.b.build_int_compare(inkwell::IntPredicate::ULT, i, len.into_int_value(), "").s()?;
        let byte = self.b.build_int_compare(inkwell::IntPredicate::ULE, x, i64t.const_int(255, false), "").s()?;
        let ok = self.b.build_and(self.b.build_and(self.b.build_and(once, u8s, "").s()?, self.b.build_and(flat, inside, "").s()?, "").s()?, byte, "").s()?;
        let f = self.cur_fn.ok_or("internal compiler error: put outside a function")?;
        let here = self.ctx.append_basic_block(f, "putb_here");
        let slow_bb = self.ctx.append_basic_block(f, "putb_slow");
        let done = self.ctx.append_basic_block(f, "putb_done");
        self.b.build_conditional_branch(ok, here, slow_bb).s()?;
        self.b.position_at_end(here);
        let data = unsafe { self.b.build_in_bounds_gep(self.val_ty(), list, &[i32t.const_int(1, false)], "data").s()? };
        let at = unsafe { self.b.build_in_bounds_gep(self.ctx.i8_type(), data, &[i], "").s()? };
        let st = self.b.build_store(at, self.b.build_int_truncate(x, self.ctx.i8_type(), "").s()?).s()?;
        self.tbaa(st, "elem")?;
        let here_end = self.b.get_insert_block().unwrap();
        self.b.build_unconditional_branch(done).s()?;
        self.b.position_at_end(slow_bb);
        let r = self.rt_list_fn("mim_put_u8_own", &[list.into(), i.into(), x.into()])?;
        let slow_end = self.b.get_insert_block().unwrap();
        self.b.build_unconditional_branch(done).s()?;
        self.b.position_at_end(done);
        let phi = self.b.build_phi(self.ptr, "list").s()?;
        phi.add_incoming(&[(&list, here_end), (&r, slow_end)]);
        Ok(phi.as_basic_value().into_pointer_value())
    }

    /// `xs` (the first `count` of them, else all) appended to the owned
    /// list of bytes `list`: held once, of bytes, one dimension, with room,
    /// and every number a byte, stored here; anything else is the
    /// runtime's mim_append_u8_i64s_own (which grows, or converts: a
    /// number that is not a byte makes the list one of i64, as `push`'s).
    fn append_u8_inline(&mut self, list: PointerValue<'ctx>, xs: &[IntValue<'ctx>], count: Option<IntValue<'ctx>>) -> R<PointerValue<'ctx>> {
        let (i64t, i32t, i8t) = (self.ctx.i64_type(), self.ctx.i32_type(), self.ctx.i8_type());
        let hdr = self.ctx.struct_type(&[i64t.into(), i32t.into(), i32t.into(), i64t.into(), self.ptr.into()], false);
        let rc = self.b.build_load(i64t, self.b.build_struct_gep(hdr, list, 0, "").s()?, "rc").s()?;
        inkwell::values::BasicValue::as_instruction_value(&rc).unwrap().set_atomic_ordering(inkwell::AtomicOrdering::Acquire).map_err(|e| e.to_string())?;
        let dtype = self.b.build_load(i32t, self.b.build_struct_gep(hdr, list, 1, "").s()?, "dtype").s()?;
        self.tbaa(dtype, "header")?;
        let rank = self.b.build_load(i32t, self.b.build_struct_gep(hdr, list, 2, "").s()?, "rank").s()?;
        self.tbaa(rank, "header")?;
        let lenp = self.b.build_struct_gep(hdr, list, 3, "").s()?;
        let len = self.b.build_load(i64t, lenp, "len").s()?;
        self.tbaa(len, "header")?;
        let len = len.into_int_value();
        let desc = self.b.build_load(self.ptr, self.b.build_struct_gep(hdr, list, 4, "").s()?, "room").s()?.into_pointer_value();
        let desc = self.b.build_ptr_to_int(desc, i64t, "").s()?;
        let n = count.unwrap_or(i64t.const_int(xs.len() as u64, false));
        // (a byte list's block: its length and a 0 after it; every number
        // of `xs` is stored, so room for all of them)
        let total = self.b.build_int_add(len, n, "").s()?;
        let need = self.b.build_int_add(len, i64t.const_int(xs.len() as u64 + 1, false), "").s()?;
        let pooled = self.pool_room(self.b.build_int_add(len, i64t.const_int(1, false), "").s()?)?;
        let known = self.b.build_int_compare(inkwell::IntPredicate::NE, desc, i64t.const_zero(), "").s()?;
        let room = self.b.build_select(known, desc, pooled, "room").s()?.into_int_value();
        // (the numbers appended, or'd: none past 255 nor negative)
        let mut all = i64t.const_zero();
        for (k, x) in xs.iter().enumerate() {
            let x = match count {
                Some(c) => {
                    let inside = self.b.build_int_compare(inkwell::IntPredicate::ULT, i64t.const_int(k as u64, false), c, "").s()?;
                    self.b.build_select(inside, *x, i64t.const_zero(), "").s()?.into_int_value()
                }
                None => *x,
            };
            all = self.b.build_or(all, x, "").s()?;
        }
        let conds = [
            self.b.build_int_compare(inkwell::IntPredicate::EQ, rc.into_int_value(), i64t.const_int(1, false), "").s()?,
            self.b.build_int_compare(inkwell::IntPredicate::EQ, dtype.into_int_value(), i32t.const_int(crate::fuse::dtype_of(El::U8) as u64, false), "").s()?,
            self.b.build_int_compare(inkwell::IntPredicate::EQ, rank.into_int_value(), i32t.const_int(1, false), "").s()?,
            self.b.build_int_compare(inkwell::IntPredicate::ULE, need, room, "").s()?,
            self.b.build_int_compare(inkwell::IntPredicate::ULE, all, i64t.const_int(255, false), "").s()?,
        ];
        let mut ok = conds[0];
        for c in &conds[1..] {
            ok = self.b.build_and(ok, *c, "").s()?;
        }
        let f = self.cur_fn.ok_or("internal compiler error: append outside a function")?;
        let here = self.ctx.append_basic_block(f, "appendb_here");
        let slow_bb = self.ctx.append_basic_block(f, "appendb_slow");
        let done = self.ctx.append_basic_block(f, "appendb_done");
        self.b.build_conditional_branch(ok, here, slow_bb).s()?;
        self.b.position_at_end(here);
        let data = unsafe { self.b.build_in_bounds_gep(self.val_ty(), list, &[i32t.const_int(1, false)], "data").s()? };
        for (k, x) in xs.iter().enumerate() {
            let at = self.b.build_int_add(len, i64t.const_int(k as u64, false), "").s()?;
            let at = unsafe { self.b.build_in_bounds_gep(i8t, data, &[at], "").s()? };
            let st = self.b.build_store(at, self.b.build_int_truncate(*x, i8t, "").s()?).s()?;
            self.tbaa(st, "elem")?;
        }
        let end = unsafe { self.b.build_in_bounds_gep(i8t, data, &[total], "").s()? };
        let st = self.b.build_store(end, i8t.const_zero()).s()?;
        self.tbaa(st, "elem")?;
        let st = self.b.build_store(lenp, total).s()?;
        self.tbaa(st, "header")?;
        let here_end = self.b.get_insert_block().unwrap();
        self.b.build_unconditional_branch(done).s()?;
        self.b.position_at_end(slow_bb);
        let xs_v: Vec<BasicValueEnum<'ctx>> = xs.iter().map(|x| (*x).into()).collect();
        let tmp = self.short_tmp(&xs_v)?;
        let rf = self.module.get_function("mim_append_u8_i64s_own").unwrap_or_else(|| self.module.add_function("mim_append_u8_i64s_own", self.ptr.fn_type(&[self.ptr.into(), self.ptr.into(), i64t.into()], false), Some(inkwell::module::Linkage::External)));
        let r = self.b.build_call(rf, &[list.into(), tmp.into(), n.into()], "").s()?.try_as_basic_value().basic().unwrap().into_pointer_value();
        let slow_end = self.b.get_insert_block().unwrap();
        self.b.build_unconditional_branch(done).s()?;
        self.b.position_at_end(done);
        let phi = self.b.build_phi(self.ptr, "list").s()?;
        phi.add_incoming(&[(&list, here_end), (&r, slow_end)]);
        Ok(phi.as_basic_value().into_pointer_value())
    }

    /// An expression's slot given IR value `v`: holding records stored flat
    /// when `v` is (fuse.rs reads it so).
    fn recs_slot(&mut self, slot: PointerValue<'ctx>, v: mimic_ir::Val, ct: Ty) {
        if self.ir_recs.contains(&v.0)
            && let Ty::Arr(El::Obj(oid), _) = ct
        {
            self.recs_slots.insert(slot, mimic_check::types::obj_tid(oid));
        }
    }

    /// Whether field `k` of record type `tid` is declared a list of bytes.
    fn field_is_bytes(&self, tid: usize, k: usize) -> bool {
        let td = &self.p.types[tid];
        let mimic_syntax::ast::TypeKind::Record(fs) = &td.decl.kind else { return false };
        fs.get(k).and_then(|f| mimic_check::types::ann_in(self.p, td.module, &f.1)) == Some(Ty::Arr(El::U8, 0))
    }

    /// [`Self::put_i64_inline`] with the runtime's call given (`slow`).
    pub(crate) fn put_i64_inline_or(&mut self, list: PointerValue<'ctx>, i: IntValue<'ctx>, x: IntValue<'ctx>, slow: &mut dyn FnMut(&mut Self) -> R<PointerValue<'ctx>>) -> R<PointerValue<'ctx>> {
        self.put_num_inline_or(list, i, x.into(), El::I64, slow)
    }

    /// [`Self::put_i64_inline_or`] on a list of `el` (i64 or f64), `x` of
    /// its kind.
    fn put_num_inline_or(&mut self, list: PointerValue<'ctx>, i: IntValue<'ctx>, x: BasicValueEnum<'ctx>, el: El, slow: &mut dyn FnMut(&mut Self) -> R<PointerValue<'ctx>>) -> R<PointerValue<'ctx>> {
        let i64t = self.ctx.i64_type();
        let i32t = self.ctx.i32_type();
        let hdr = self.ctx.struct_type(&[i64t.into(), i32t.into(), i32t.into(), i64t.into(), self.ptr.into()], false);
        // the kind (dtype and rank side by side, one 64-bit load, as an
        // index check reads it) and the length read before the count: the
        // count's acquire keeps later reads after it, so read first they
        // are the same reads as an `xs[j]` just before (insertion sort's
        // `put(xs, j + 1, xs[j])`) and are not made again
        let kind = self.b.build_load(i64t, self.b.build_struct_gep(hdr, list, 1, "").s()?, "kind").s()?;
        self.tbaa(kind, "header")?;
        let len = self.b.build_load(i64t, self.b.build_struct_gep(hdr, list, 3, "").s()?, "len").s()?;
        self.tbaa(len, "header")?;
        let len = len.into_int_value();
        let rc = self.b.build_load(i64t, self.b.build_struct_gep(hdr, list, 0, "").s()?, "rc").s()?;
        inkwell::values::BasicValue::as_instruction_value(&rc).unwrap().set_atomic_ordering(inkwell::AtomicOrdering::Acquire).map_err(|e| e.to_string())?;
        let once = self.b.build_int_compare(inkwell::IntPredicate::EQ, rc.into_int_value(), i64t.const_int(1, false), "").s()?;
        let ints = self.kind_is(kind.into_int_value(), el)?; // its kind, one dimension
        let inside = self.b.build_int_compare(inkwell::IntPredicate::ULT, i, len, "").s()?;
        let ok = self.b.build_and(self.b.build_and(once, ints, "").s()?, inside, "").s()?;
        let f = self.cur_fn.ok_or("internal compiler error: put outside a function")?;
        let here = self.ctx.append_basic_block(f, "put_here");
        let slow_bb = self.ctx.append_basic_block(f, "put_slow");
        let done = self.ctx.append_basic_block(f, "put_done");
        self.b.build_conditional_branch(ok, here, slow_bb).s()?;
        self.b.position_at_end(here);
        let data = unsafe { self.b.build_in_bounds_gep(self.val_ty(), list, &[i32t.const_int(1, false)], "data").s()? };
        let at = unsafe { self.b.build_in_bounds_gep(x.get_type(), data, &[i], "").s()? };
        let st = self.b.build_store(at, x).s()?;
        self.tbaa(st, "elem")?;
        let here_end = self.b.get_insert_block().unwrap();
        self.b.build_unconditional_branch(done).s()?;
        self.b.position_at_end(slow_bb);
        let r = slow(self)?;
        let slow_end = self.b.get_insert_block().unwrap();
        self.b.build_unconditional_branch(done).s()?;
        self.b.position_at_end(done);
        let phi = self.b.build_phi(self.ptr, "list").s()?;
        phi.add_incoming(&[(&list, here_end), (&r, slow_end)]);
        Ok(phi.as_basic_value().into_pointer_value())
    }

    /// `push(xs, x)` / `concat(xs, [a b …])` on the owned list `xs`: held
    /// once, of i64, one dimension, with room already for the new numbers
    /// (a list grown in place keeps its room in `desc`), they are stored
    /// here and the length raised; anything else (a short list in a pool,
    /// one that must grow, shared or of another type) is `slow`'s, the
    /// runtime's mim_push_i64_own or mim_concat_i64_own.
    pub(crate) fn append_i64_inline(&mut self, list: PointerValue<'ctx>, xs: &[IntValue<'ctx>], slow: &mut dyn FnMut(&mut Self) -> R<PointerValue<'ctx>>) -> R<PointerValue<'ctx>> {
        let xs: Vec<BasicValueEnum<'ctx>> = xs.iter().map(|x| (*x).into()).collect();
        self.append_num_inline(list, &xs, El::I64, slow)
    }

    /// [`Self::append_i64_inline`] onto a list of `el` (i64 or f64), the
    /// numbers of its kind.
    fn append_num_inline(&mut self, list: PointerValue<'ctx>, xs: &[BasicValueEnum<'ctx>], el: El, slow: &mut dyn FnMut(&mut Self) -> R<PointerValue<'ctx>>) -> R<PointerValue<'ctx>> {
        self.append_num_inline_n(list, xs, None, el, slow)
    }

    /// The numbers of a short list kept in registers whose length is known
    /// only when running (mimic_ir::Change::Short): its length, then its
    /// numbers.
    fn short_parts(&mut self, v: V<'ctx>) -> R<(Vec<IntValue<'ctx>>, IntValue<'ctx>)> {
        let V::A(a, El::I64) = v else { return Err("internal compiler error: a short append of a value not in registers".into()) };
        let n = self.to_i64(self.elem_at(a, El::I64, 0)?)?;
        let mut xs = Vec::new();
        for k in 1..a.get_type().len() {
            xs.push(self.to_i64(self.elem_at(a, El::I64, k)?)?);
        }
        Ok((xs, n))
    }

    /// The numbers stored in a block of the function's frame (for a call
    /// of the runtime that reads them through a pointer).
    fn short_tmp(&mut self, xs: &[BasicValueEnum<'ctx>]) -> R<PointerValue<'ctx>> {
        let i64t = self.ctx.i64_type();
        let tmp = self.entry_alloca_ty(i64t.array_type(xs.len() as u32).into(), "short")?;
        for (k, x) in xs.iter().enumerate() {
            let at = unsafe { self.b.build_in_bounds_gep(i64t, tmp, &[i64t.const_int(k as u64, false)], "").s()? };
            self.b.build_store(at, *x).s()?;
        }
        Ok(tmp)
    }

    /// mim_concat_i64_own(list, ys, n): the runtime's append of `n`
    /// numbers read from memory.
    fn concat_i64_own(&mut self, list: PointerValue<'ctx>, ys: PointerValue<'ctx>, n: IntValue<'ctx>) -> R<PointerValue<'ctx>> {
        let i64t = self.ctx.i64_type();
        let f = self.module.get_function("mim_concat_i64_own").unwrap_or_else(|| self.module.add_function("mim_concat_i64_own", self.ptr.fn_type(&[self.ptr.into(), self.ptr.into(), i64t.into()], false), Some(inkwell::module::Linkage::External)));
        Ok(self.b.build_call(f, &[list.into(), ys.into(), n.into()], "").s()?.try_as_basic_value().basic().unwrap().into_pointer_value())
    }

    /// `concat(xs, ys)` on a list kept in registers, `ys` a short list kept
    /// in registers whose length `cnt` is known only when running: while
    /// there is room for all its numbers, all are stored (those past `cnt`
    /// lie past the new length, where the next append writes) and the
    /// length raised by `cnt`; else the runtime's, from memory.
    /// `f` with the list kept in registers it changes taken as one of
    /// bytes when `bytes` (a record's field of bytes, `reg_u8`).
    /// `f` changing the list kept in registers `list` into `dst`, as one of
    /// bytes when `list` is one (`reg_bytes`), and so `dst` too.
    fn reg_bytes_of<T>(&mut self, list: u32, dst: u32, f: impl FnOnce(&mut Self) -> R<T>) -> R<T> {
        let bytes = self.reg_bytes.contains(&list);
        if bytes {
            self.reg_bytes.insert(dst);
        }
        self.reg_bytes_if(bytes, f)
    }

    fn reg_bytes_if<T>(&mut self, bytes: bool, f: impl FnOnce(&mut Self) -> R<T>) -> R<T> {
        let was = std::mem::replace(&mut self.reg_u8, bytes);
        let r = f(self);
        self.reg_u8 = was;
        r
    }

    /// The bytes a list kept in registers needs for `end` elements: 8 each,
    /// or one each and a 0 after them for one of bytes (`reg_u8`).
    fn reg_need(&mut self, end: IntValue<'ctx>) -> R<IntValue<'ctx>> {
        let i64t = self.ctx.i64_type();
        if self.reg_u8 { self.b.build_int_add(end, i64t.const_int(1, false), "").s() } else { self.b.build_int_mul(end, i64t.const_int(8, false), "").s() }
    }

    /// Element `at` of the data of a list kept in registers set to `x` (a
    /// byte of one of bytes, `reg_u8`).
    fn reg_store_el(&mut self, data: PointerValue<'ctx>, at: IntValue<'ctx>, x: IntValue<'ctx>) -> R<()> {
        let (t, x) = if self.reg_u8 { (self.ctx.i8_type(), self.b.build_int_truncate(x, self.ctx.i8_type(), "").s()?) } else { (self.ctx.i64_type(), x) };
        let ptr = unsafe { self.b.build_in_bounds_gep(t, data, &[at], "").s()? };
        let st = self.b.build_store(ptr, x).s()?;
        self.tbaa(st, "elem")
    }

    /// `fits` and, for a list of bytes (`reg_u8`), every number of `xs`
    /// (the first `cnt` of them) a byte, with the 0 after the list's new
    /// end written when it holds (the room has it).
    fn reg_fits_bytes(&mut self, fits: IntValue<'ctx>, xs: &[IntValue<'ctx>], cnt: Option<IntValue<'ctx>>) -> R<IntValue<'ctx>> {
        if !self.reg_u8 {
            return Ok(fits);
        }
        let i64t = self.ctx.i64_type();
        let mut all = i64t.const_zero();
        for (k, x) in xs.iter().enumerate() {
            let x = match cnt {
                Some(c) => {
                    let inside = self.b.build_int_compare(inkwell::IntPredicate::ULT, i64t.const_int(k as u64, false), c, "").s()?;
                    self.b.build_select(inside, *x, i64t.const_zero(), "").s()?.into_int_value()
                }
                None => *x,
            };
            all = self.b.build_or(all, x, "").s()?;
        }
        let byte = self.b.build_int_compare(inkwell::IntPredicate::ULE, all, i64t.const_int(255, false), "").s()?;
        self.b.build_and(fits, byte, "").s()
    }

    /// The 0 after a list of bytes' new end (`reg_u8`; nothing otherwise).
    fn reg_end_zero(&mut self, data: PointerValue<'ctx>, end: IntValue<'ctx>) -> R<()> {
        if self.reg_u8 {
            let z = self.ctx.i64_type().const_zero();
            self.reg_store_el(data, end, z)?;
        }
        Ok(())
    }

    /// The runtime's append of the `cnt` numbers at `tmp` to a list kept
    /// in registers (written back first): of i64, or of bytes (`reg_u8`,
    /// each checked a byte).
    fn reg_append_rt(&mut self, p: PointerValue<'ctx>, tmp: PointerValue<'ctx>, cnt: IntValue<'ctx>) -> R<PointerValue<'ctx>> {
        if self.reg_u8 {
            let i64t = self.ctx.i64_type();
            let rf = self.module.get_function("mim_concat_u8_i64s_own").unwrap_or_else(|| self.module.add_function("mim_concat_u8_i64s_own", self.ptr.fn_type(&[self.ptr.into(), self.ptr.into(), i64t.into()], false), Some(inkwell::module::Linkage::External)));
            return Ok(self.b.build_call(rf, &[p.into(), tmp.into(), cnt.into()], "").s()?.try_as_basic_value().basic().unwrap().into_pointer_value());
        }
        self.concat_i64_own(p, tmp, cnt)
    }

    fn reg_short(&mut self, (p, n, room): (PointerValue<'ctx>, IntValue<'ctx>, IntValue<'ctx>), xs: &[IntValue<'ctx>], cnt: IntValue<'ctx>) -> R<(PointerValue<'ctx>, IntValue<'ctx>, IntValue<'ctx>)> {
        let i64t = self.ctx.i64_type();
        let i32t = self.ctx.i32_type();
        let end = self.b.build_int_add(n, i64t.const_int(xs.len() as u64, false), "").s()?;
        let need = self.reg_need(end)?;
        let fits = self.b.build_int_compare(inkwell::IntPredicate::ULE, need, room, "").s()?;
        let fits = self.reg_fits_bytes(fits, xs, Some(cnt))?;
        let f = self.cur_fn.ok_or("internal compiler error: concat outside a function")?;
        let here = self.ctx.append_basic_block(f, "short_here");
        let slow = self.ctx.append_basic_block(f, "short_grow");
        let done = self.ctx.append_basic_block(f, "short_done");
        self.b.build_conditional_branch(fits, here, slow).s()?;
        self.b.position_at_end(here);
        let data = unsafe { self.b.build_in_bounds_gep(self.val_ty(), p, &[i32t.const_int(1, false)], "data").s()? };
        for (k, x) in xs.iter().enumerate() {
            let at = self.b.build_int_add(n, i64t.const_int(k as u64, false), "").s()?;
            self.reg_store_el(data, at, *x)?;
        }
        let n2 = self.b.build_int_add(n, cnt, "").s()?;
        self.reg_end_zero(data, n2)?;
        let here_end = self.b.get_insert_block().unwrap();
        self.b.build_unconditional_branch(done).s()?;
        self.b.position_at_end(slow);
        self.reg_sync(p, n)?;
        let xs_b: Vec<BasicValueEnum<'ctx>> = xs.iter().map(|x| (*x).into()).collect();
        let tmp = self.short_tmp(&xs_b)?;
        let r = self.reg_append_rt(p, tmp, cnt)?;
        let (rn, rroom) = self.reg_header(r)?;
        let slow_end = self.b.get_insert_block().unwrap();
        self.b.build_unconditional_branch(done).s()?;
        self.b.position_at_end(done);
        let pp = self.b.build_phi(self.ptr, "list").s()?;
        pp.add_incoming(&[(&p, here_end), (&r, slow_end)]);
        let np = self.b.build_phi(i64t, "len").s()?;
        np.add_incoming(&[(&n2, here_end), (&rn, slow_end)]);
        let rp = self.b.build_phi(i64t, "room").s()?;
        rp.add_incoming(&[(&room, here_end), (&rroom, slow_end)]);
        Ok((pp.as_basic_value().into_pointer_value(), np.as_basic_value().into_int_value(), rp.as_basic_value().into_int_value()))
    }

    /// Appends of numbers one after another onto a list kept in registers
    /// (`push`es, short lists, short lists of a length known only when
    /// running: `(numbers, that length)`): while there is room for all of
    /// them at their longest, all stored here after one check; else each
    /// the way it is alone (the runtime's when the list must grow).
    fn reg_append_group(&mut self, (p, n, room): (PointerValue<'ctx>, IntValue<'ctx>, IntValue<'ctx>), group: &[(Vec<IntValue<'ctx>>, Option<IntValue<'ctx>>)]) -> R<(PointerValue<'ctx>, IntValue<'ctx>, IntValue<'ctx>)> {
        if let [(xs, None)] = group
            && xs.len() == 1
        {
            return self.reg_push((p, n, room), xs[0]);
        }
        if let [(xs, Some(cnt))] = group {
            return self.reg_short((p, n, room), xs, *cnt);
        }
        let i64t = self.ctx.i64_type();
        let i32t = self.ctx.i32_type();
        let cap: usize = group.iter().map(|g| g.0.len()).sum();
        let end = self.b.build_int_add(n, i64t.const_int(cap as u64, false), "").s()?;
        let need = self.reg_need(end)?;
        let mut fits = self.b.build_int_compare(inkwell::IntPredicate::ULE, need, room, "").s()?;
        for (xs, cnt) in group {
            fits = self.reg_fits_bytes(fits, xs, *cnt)?;
        }
        let f = self.cur_fn.ok_or("internal compiler error: concat outside a function")?;
        let here = self.ctx.append_basic_block(f, "appends_here");
        let slow = self.ctx.append_basic_block(f, "appends_grow");
        let done = self.ctx.append_basic_block(f, "appends_done");
        self.b.build_conditional_branch(fits, here, slow).s()?;
        self.b.position_at_end(here);
        let data = unsafe { self.b.build_in_bounds_gep(self.val_ty(), p, &[i32t.const_int(1, false)], "data").s()? };
        let mut at = n;
        for (xs, cnt) in group {
            for (k, x) in xs.iter().enumerate() {
                let ix = self.b.build_int_add(at, i64t.const_int(k as u64, false), "").s()?;
                self.reg_store_el(data, ix, *x)?;
            }
            let step = cnt.unwrap_or(i64t.const_int(xs.len() as u64, false));
            at = self.b.build_int_add(at, step, "").s()?;
        }
        self.reg_end_zero(data, at)?;
        let here_end = self.b.get_insert_block().unwrap();
        self.b.build_unconditional_branch(done).s()?;
        self.b.position_at_end(slow);
        let mut t = (p, n, room);
        for (xs, cnt) in group {
            t = match cnt {
                Some(c) => self.reg_short(t, xs, *c)?,
                None => {
                    for x in xs {
                        t = self.reg_push(t, *x)?;
                    }
                    t
                }
            };
        }
        let slow_end = self.b.get_insert_block().unwrap();
        self.b.build_unconditional_branch(done).s()?;
        self.b.position_at_end(done);
        let pp = self.b.build_phi(self.ptr, "list").s()?;
        pp.add_incoming(&[(&p, here_end), (&t.0, slow_end)]);
        let np = self.b.build_phi(i64t, "len").s()?;
        np.add_incoming(&[(&at, here_end), (&t.1, slow_end)]);
        let rp = self.b.build_phi(i64t, "room").s()?;
        rp.add_incoming(&[(&room, here_end), (&t.2, slow_end)]);
        Ok((pp.as_basic_value().into_pointer_value(), np.as_basic_value().into_int_value(), rp.as_basic_value().into_int_value()))
    }

    /// `concat(xs, x ⥊ [cnt])` on a list kept in registers: while there is
    /// room for the copies and three more, written here four at a time
    /// (the last four may pass the new length, into the room); else (or a
    /// negative count, which stops the program there) the runtime's.
    fn reg_fill(&mut self, (p, n, room): (PointerValue<'ctx>, IntValue<'ctx>, IntValue<'ctx>), x: IntValue<'ctx>, cnt: IntValue<'ctx>) -> R<(PointerValue<'ctx>, IntValue<'ctx>, IntValue<'ctx>)> {
        let i64t = self.ctx.i64_type();
        let i32t = self.ctx.i32_type();
        let end = self.b.build_int_add(n, cnt, "").s()?;
        let need = self.reg_need(self.b.build_int_add(end, i64t.const_int(3, false), "").s()?)?;
        let fits = self.b.build_int_compare(inkwell::IntPredicate::ULE, need, room, "").s()?;
        let fits = self.reg_fits_bytes(fits, &[x], None)?;
        let sane = self.b.build_int_compare(inkwell::IntPredicate::SGE, cnt, i64t.const_zero(), "").s()?;
        let ok = self.b.build_and(fits, sane, "").s()?;
        let f = self.cur_fn.ok_or("internal compiler error: concat outside a function")?;
        let pre = self.b.get_insert_block().unwrap();
        let here = self.ctx.append_basic_block(f, "fill_here");
        let body = self.ctx.append_basic_block(f, "fill_body");
        let slow = self.ctx.append_basic_block(f, "fill_grow");
        let done = self.ctx.append_basic_block(f, "fill_done");
        self.b.build_conditional_branch(ok, here, slow).s()?;
        self.b.position_at_end(here);
        let data = unsafe { self.b.build_in_bounds_gep(self.val_ty(), p, &[i32t.const_int(1, false)], "data").s()? };
        let any = self.b.build_int_compare(inkwell::IntPredicate::SGT, cnt, i64t.const_zero(), "").s()?;
        self.b.build_conditional_branch(any, body, done).s()?;
        self.b.position_at_end(body);
        let j = self.b.build_phi(i64t, "fj").s()?;
        let jv = j.as_basic_value().into_int_value();
        for k in 0..4u64 {
            let at = self.b.build_int_add(jv, i64t.const_int(k, false), "").s()?;
            self.reg_store_el(data, at, x)?;
        }
        let j4 = self.b.build_int_add(jv, i64t.const_int(4, false), "").s()?;
        let more = self.b.build_int_compare(inkwell::IntPredicate::SLT, j4, end, "").s()?;
        // (a list of bytes: the 0 after its end, over the copies past it)
        if self.reg_u8 {
            let fin = self.ctx.append_basic_block(f, "fill_end");
            self.b.build_conditional_branch(more, body, fin).s()?;
            self.b.position_at_end(fin);
            self.reg_end_zero(data, end)?;
            self.b.build_unconditional_branch(done).s()?;
        } else {
            self.b.build_conditional_branch(more, body, done).s()?;
        }
        let body_end = if self.reg_u8 { self.b.get_insert_block().unwrap() } else { body };
        j.add_incoming(&[(&n, here), (&j4, body)]);
        let _ = pre;
        self.b.position_at_end(slow);
        self.reg_sync(p, n)?;
        let fname = if self.reg_u8 { "mim_fill_u8_own" } else { "mim_fill_i64_own" };
        let ff = self.module.get_function(fname).unwrap_or_else(|| self.module.add_function(fname, self.ptr.fn_type(&[self.ptr.into(), i64t.into(), i64t.into()], false), Some(inkwell::module::Linkage::External)));
        let l = self.b.build_call(ff, &[p.into(), x.into(), cnt.into()], "").s()?.try_as_basic_value().basic().unwrap().into_pointer_value();
        let (n2, r2) = self.reg_header(l)?;
        let slow_end = self.b.get_insert_block().unwrap();
        self.b.build_unconditional_branch(done).s()?;
        self.b.position_at_end(done);
        // (a list of bytes with nothing to copy: its 0 written in `here`)
        let pp = self.b.build_phi(self.ptr, "list").s()?;
        pp.add_incoming(&[(&p, here), (&p, body_end), (&l, slow_end)]);
        let np = self.b.build_phi(i64t, "len").s()?;
        np.add_incoming(&[(&end, here), (&end, body_end), (&n2, slow_end)]);
        let rp = self.b.build_phi(i64t, "room").s()?;
        rp.add_incoming(&[(&room, here), (&room, body_end), (&r2, slow_end)]);
        Ok((pp.as_basic_value().into_pointer_value(), np.as_basic_value().into_int_value(), rp.as_basic_value().into_int_value()))
    }

    /// [`Self::append_num_inline`], of which only the first `count` are
    /// appended when it is given (all are stored: room for them all).
    fn append_num_inline_n(&mut self, list: PointerValue<'ctx>, xs: &[BasicValueEnum<'ctx>], count: Option<IntValue<'ctx>>, el: El, slow: &mut dyn FnMut(&mut Self) -> R<PointerValue<'ctx>>) -> R<PointerValue<'ctx>> {
        let i64t = self.ctx.i64_type();
        let i32t = self.ctx.i32_type();
        let hdr = self.ctx.struct_type(&[i64t.into(), i32t.into(), i32t.into(), i64t.into(), self.ptr.into()], false);
        let rc = self.b.build_load(i64t, self.b.build_struct_gep(hdr, list, 0, "").s()?, "rc").s()?;
        inkwell::values::BasicValue::as_instruction_value(&rc).unwrap().set_atomic_ordering(inkwell::AtomicOrdering::Acquire).map_err(|e| e.to_string())?;
        let dtype = self.b.build_load(i32t, self.b.build_struct_gep(hdr, list, 1, "").s()?, "dtype").s()?;
        self.tbaa(dtype, "header")?;
        let dtype = dtype.into_int_value();
        let rank = self.b.build_load(i32t, self.b.build_struct_gep(hdr, list, 2, "").s()?, "rank").s()?;
        self.tbaa(rank, "header")?;
        let rank = rank.into_int_value();
        let lenp = self.b.build_struct_gep(hdr, list, 3, "").s()?;
        let len = self.b.build_load(i64t, lenp, "len").s()?;
        self.tbaa(len, "header")?;
        let len = len.into_int_value();
        let room = self.b.build_load(self.ptr, self.b.build_struct_gep(hdr, list, 4, "").s()?, "room").s()?.into_pointer_value();
        let room = self.b.build_ptr_to_int(room, i64t, "").s()?;
        let n = self.b.build_int_add(len, i64t.const_int(xs.len() as u64, false), "").s()?;
        let need = self.b.build_int_mul(n, i64t.const_int(8, false), "").s()?;
        let once = self.b.build_int_compare(inkwell::IntPredicate::EQ, rc.into_int_value(), i64t.const_int(1, false), "").s()?;
        let ints = self.b.build_int_compare(inkwell::IntPredicate::EQ, dtype, i32t.const_int(crate::fuse::dtype_of(el) as u64, false), "").s()?;
        let flat = self.b.build_int_compare(inkwell::IntPredicate::EQ, rank, i32t.const_int(1, false), "").s()?;
        let room = self.room_of(room, len)?;
        let fits = self.b.build_int_compare(inkwell::IntPredicate::ULE, need, room, "").s()?;
        let ok = self.b.build_and(self.b.build_and(once, ints, "").s()?, self.b.build_and(flat, fits, "").s()?, "").s()?;
        let f = self.cur_fn.ok_or("internal compiler error: push outside a function")?;
        let here = self.ctx.append_basic_block(f, "append_here");
        let slow_bb = self.ctx.append_basic_block(f, "append_slow");
        let done = self.ctx.append_basic_block(f, "append_done");
        self.b.build_conditional_branch(ok, here, slow_bb).s()?;
        self.b.position_at_end(here);
        let data = unsafe { self.b.build_in_bounds_gep(self.val_ty(), list, &[i32t.const_int(1, false)], "data").s()? };
        for (k, x) in xs.iter().enumerate() {
            let at = self.b.build_int_add(len, i64t.const_int(k as u64, false), "").s()?;
            let at = unsafe { self.b.build_in_bounds_gep(x.get_type(), data, &[at], "").s()? };
            let st = self.b.build_store(at, *x).s()?;
            self.tbaa(st, "elem")?;
        }
        let n = match count {
            Some(c) => self.b.build_int_add(len, c, "").s()?,
            None => n,
        };
        let st = self.b.build_store(lenp, n).s()?;
        self.tbaa(st, "header")?;
        let here_end = self.b.get_insert_block().unwrap();
        self.b.build_unconditional_branch(done).s()?;
        self.b.position_at_end(slow_bb);
        let r = slow(self)?;
        let slow_end = self.b.get_insert_block().unwrap();
        self.b.build_unconditional_branch(done).s()?;
        self.b.position_at_end(done);
        let phi = self.b.build_phi(self.ptr, "list").s()?;
        phi.add_incoming(&[(&list, here_end), (&r, slow_end)]);
        Ok(phi.as_basic_value().into_pointer_value())
    }

    /// The room in bytes of a list of i64 of length `len` whose header's
    /// `desc` is `desc` (as a number).
    fn room_of(&mut self, desc: IntValue<'ctx>, len: IntValue<'ctx>) -> R<IntValue<'ctx>> {
        let i64t = self.ctx.i64_type();
        // (desc 0: a list in one of the runtime's pools, whose block holds
        // the bytes of its length's class (pool_room, size_class in
        // mimic_rt.c); past them, not known, and the runtime asks the
        // allocator. A row grown by `push` to 45 numbers called the runtime
        // for its first 32: levenshtein)
        // (a list of bytes kept in registers: its bytes and a 0)
        let old = if self.reg_u8 { self.b.build_int_add(len, i64t.const_int(1, false), "").s()? } else { self.b.build_int_mul(len, i64t.const_int(8, false), "").s()? };
        let pooled = self.pool_room(old)?;
        let known = self.b.build_int_compare(inkwell::IntPredicate::NE, desc, i64t.const_zero(), "").s()?;
        Ok(self.b.build_select(known, desc, pooled, "room").s()?.into_int_value())
    }

    /// The header of the list of i64 `p`: its length and room, loaded.
    pub(crate) fn reg_header(&mut self, p: PointerValue<'ctx>) -> R<(IntValue<'ctx>, IntValue<'ctx>)> {
        let i64t = self.ctx.i64_type();
        let hdr = self.val_ty();
        let len = self.b.build_load(i64t, self.b.build_struct_gep(hdr, p, 3, "").s()?, "len").s()?;
        self.tbaa(len, "header")?;
        let len = len.into_int_value();
        let desc = self.b.build_load(self.ptr, self.b.build_struct_gep(hdr, p, 4, "").s()?, "room").s()?.into_pointer_value();
        let desc = self.b.build_ptr_to_int(desc, i64t, "").s()?;
        Ok((len, self.room_of(desc, len)?))
    }

    /// The length `len` (in registers) written into the list's header.
    pub(crate) fn reg_sync(&mut self, p: PointerValue<'ctx>, len: IntValue<'ctx>) -> R<()> {
        let st = self.b.build_store(self.b.build_struct_gep(self.val_ty(), p, 3, "").s()?, len).s()?;
        self.tbaa(st, "header")
    }

    /// Element `i` of a list kept in registers (held once, of i64): one
    /// bounds check against the length in registers.
    /// A check made before the loop (`pre`): when it held, on to `fast`;
    /// else on here, to a block of its own (for the exact check).
    fn pre_checked(&mut self, pre: Option<IntValue<'ctx>>, fast: inkwell::basic_block::BasicBlock<'ctx>) -> R<()> {
        let Some(ok) = pre else { return Ok(()) };
        let f = self.cur_fn.ok_or("internal compiler error: a check outside a function")?;
        let exact = self.ctx.append_basic_block(f, "idx_exact");
        let expect = self.module.get_function("llvm.expect.i1").unwrap_or_else(|| {
            let bt = self.ctx.bool_type();
            self.module.add_function("llvm.expect.i1", bt.fn_type(&[bt.into(), bt.into()], false), None)
        });
        let ok = self.b.build_call(expect, &[ok.into(), self.ctx.bool_type().const_int(1, false).into()], "").s()?.try_as_basic_value().basic().unwrap().into_int_value();
        self.b.build_conditional_branch(ok, fast, exact).s()?;
        self.b.position_at_end(exact);
        Ok(())
    }

    /// `pre`: a check made before the loop that `i` is in range (the
    /// exact check made only when it failed).
    fn reg_index(&mut self, p: PointerValue<'ctx>, len: IntValue<'ctx>, i: IntValue<'ctx>, pre: Option<IntValue<'ctx>>) -> R<IntValue<'ctx>> {
        let i64t = self.ctx.i64_type();
        let i32t = self.ctx.i32_type();
        let f = self.cur_fn.ok_or("internal compiler error: index outside a function")?;
        let fast = self.ctx.append_basic_block(f, "idx_fast");
        let bad = self.ctx.append_basic_block(f, "idx_bad");
        self.pre_checked(pre, fast)?;
        let ok = self.b.build_int_compare(inkwell::IntPredicate::ULT, i, len, "").s()?;
        self.b.build_conditional_branch(ok, fast, bad).s()?;
        self.b.position_at_end(bad);
        self.reg_sync(p, len)?;
        self.call_rt("mim_index_fail", &[p.into(), i.into()])?;
        self.b.build_unreachable().s()?;
        self.b.position_at_end(fast);
        let data = unsafe { self.b.build_in_bounds_gep(self.val_ty(), p, &[i32t.const_int(1, false)], "data").s()? };
        // (a list of bytes, `reg_u8`: a byte, as a number)
        let et = if self.reg_u8 { self.ctx.i8_type() } else { i64t };
        let at = unsafe { self.b.build_in_bounds_gep(et, data, &[i], "").s()? };
        let x = self.b.build_load(et, at, "").s()?;
        self.tbaa(x, "elem")?;
        if self.reg_u8 {
            return self.b.build_int_z_extend(x.into_int_value(), i64t, "").s();
        }
        Ok(x.into_int_value())
    }

    /// `push(xs, x)` on a list kept in registers: stored in place while it
    /// has room, else the runtime grows it (its header brought up to date
    /// first, its new length and room read back after).
    fn reg_push(&mut self, (p, len, room): (PointerValue<'ctx>, IntValue<'ctx>, IntValue<'ctx>), x: IntValue<'ctx>) -> R<(PointerValue<'ctx>, IntValue<'ctx>, IntValue<'ctx>)> {
        let i64t = self.ctx.i64_type();
        let i32t = self.ctx.i32_type();
        let n = self.b.build_int_add(len, i64t.const_int(1, false), "").s()?;
        let need = self.reg_need(n)?;
        let fits = self.b.build_int_compare(inkwell::IntPredicate::ULE, need, room, "").s()?;
        let fits = self.reg_fits_bytes(fits, &[x], None)?;
        let f = self.cur_fn.ok_or("internal compiler error: push outside a function")?;
        let here = self.ctx.append_basic_block(f, "push_here");
        let slow = self.ctx.append_basic_block(f, "push_grow");
        let done = self.ctx.append_basic_block(f, "push_done");
        self.b.build_conditional_branch(fits, here, slow).s()?;
        self.b.position_at_end(here);
        let data = unsafe { self.b.build_in_bounds_gep(self.val_ty(), p, &[i32t.const_int(1, false)], "data").s()? };
        self.reg_store_el(data, len, x)?;
        self.reg_end_zero(data, n)?;
        let here_end = self.b.get_insert_block().unwrap();
        self.b.build_unconditional_branch(done).s()?;
        self.b.position_at_end(slow);
        self.reg_sync(p, len)?;
        let r = if self.reg_u8 {
            let tmp = self.short_tmp(&[x.into()])?;
            self.reg_append_rt(p, tmp, i64t.const_int(1, false))?
        } else {
            self.rt_list_fn("mim_push_i64_own", &[p.into(), x.into()])?
        };
        let (rn, rroom) = self.reg_header(r)?;
        let slow_end = self.b.get_insert_block().unwrap();
        self.b.build_unconditional_branch(done).s()?;
        self.b.position_at_end(done);
        let pp = self.b.build_phi(self.ptr, "list").s()?;
        pp.add_incoming(&[(&p, here_end), (&r, slow_end)]);
        let np = self.b.build_phi(i64t, "len").s()?;
        np.add_incoming(&[(&n, here_end), (&rn, slow_end)]);
        let rp = self.b.build_phi(i64t, "room").s()?;
        rp.add_incoming(&[(&room, here_end), (&rroom, slow_end)]);
        Ok((pp.as_basic_value().into_pointer_value(), np.as_basic_value().into_int_value(), rp.as_basic_value().into_int_value()))
    }

    /// `concat(xs, ys)` on a list kept in registers, `ys` a list of i64 on
    /// the heap (lent): its numbers copied in place while there is room
    /// (none at all for an empty one, `qoi`'s `flush` when no run ends),
    /// else the runtime's, the header written first and read back after.
    fn reg_concat(&mut self, (p, n, room): (PointerValue<'ctx>, IntValue<'ctx>, IntValue<'ctx>), ys: PointerValue<'ctx>) -> R<(PointerValue<'ctx>, IntValue<'ctx>, IntValue<'ctx>)> {
        let i64t = self.ctx.i64_type();
        let i32t = self.ctx.i32_type();
        let i8t = self.ctx.i8_type();
        let hdr = self.val_ty();
        // (one 64-bit load checks the kind: i64, one dimension)
        let kind = self.b.build_load(i64t, self.b.build_struct_gep(hdr, ys, 1, "").s()?, "").s()?;
        self.tbaa(kind, "header")?;
        let little = self.module.get_data_layout().as_str().to_string_lossy().starts_with('e');
        // (onto a list of bytes, `reg_u8`: a list of bytes copied here)
        let dt = if self.reg_u8 { crate::fuse::dtype_of(El::U8) as u64 } else { 0 };
        let want = if little { (1u64 << 32) | dt } else { (dt << 32) | 1 };
        let ok_k = self.b.build_int_compare(inkwell::IntPredicate::EQ, kind.into_int_value(), i64t.const_int(want, false), "").s()?;
        let m = self.b.build_load(i64t, self.b.build_struct_gep(hdr, ys, 3, "").s()?, "len").s()?;
        self.tbaa(m, "header")?;
        let m = m.into_int_value();
        let total = self.b.build_int_add(n, m, "").s()?;
        let need = self.reg_need(total)?;
        let fits = self.b.build_int_compare(inkwell::IntPredicate::ULE, need, room, "").s()?;
        let go = self.b.build_and(ok_k, fits, "").s()?;
        let f = self.cur_fn.ok_or("internal compiler error: concat outside a function")?;
        let here = self.ctx.append_basic_block(f, "concat_here");
        let slow = self.ctx.append_basic_block(f, "concat_grow");
        let done = self.ctx.append_basic_block(f, "concat_done");
        self.b.build_conditional_branch(go, here, slow).s()?;
        self.b.position_at_end(here);
        let data = unsafe { self.b.build_in_bounds_gep(hdr, p, &[i32t.const_int(1, false)], "data").s()? };
        let (et, es, al) = if self.reg_u8 { (i8t, 1, 1) } else { (i64t, 8, 8) };
        let at = unsafe { self.b.build_in_bounds_gep(et, data, &[n], "").s()? };
        let src = unsafe { self.b.build_in_bounds_gep(hdr, ys, &[i32t.const_int(1, false)], "data").s()? };
        let bytes = self.b.build_int_mul(m, i64t.const_int(es, false), "").s()?;
        if self.reg_u8 {
            // (bytes: 1 … 4 of them, a UTF-8 character's, copied straight,
            // by a switch on the count; more by memcpy, which a few bytes
            // would pay a call for)
            let copied = self.ctx.append_basic_block(f, "concat_copied");
            let wide = self.ctx.append_basic_block(f, "concat_wide");
            let cases: Vec<_> = (1..=4u64).map(|k| (k, self.ctx.append_basic_block(f, "concat_n"))).collect();
            let sw: Vec<_> = cases.iter().map(|(k, bb)| (i64t.const_int(*k, false), *bb)).collect();
            self.b.build_switch(m, wide, &sw).s()?;
            for (k, bb) in &cases {
                self.b.position_at_end(*bb);
                for j in 0..*k {
                    let jv = i64t.const_int(j, false);
                    let x = self.b.build_load(i8t, unsafe { self.b.build_in_bounds_gep(i8t, src, &[jv], "").s()? }, "").s()?;
                    self.tbaa(x, "elem")?;
                    let st = self.b.build_store(unsafe { self.b.build_in_bounds_gep(i8t, at, &[jv], "").s()? }, x).s()?;
                    self.tbaa(st, "elem")?;
                }
                self.b.build_unconditional_branch(copied).s()?;
            }
            self.b.position_at_end(wide);
            self.b.build_memcpy(at, al, src, al, bytes).map_err(|e| e.to_string())?;
            self.b.build_unconditional_branch(copied).s()?;
            self.b.position_at_end(copied);
        } else {
            self.b.build_memcpy(at, al, src, al, bytes).map_err(|e| e.to_string())?;
        }
        self.reg_end_zero(data, total)?;
        let here_end = self.b.get_insert_block().unwrap();
        self.b.build_unconditional_branch(done).s()?;
        self.b.position_at_end(slow);
        self.reg_sync(p, n)?;
        let cname = if self.reg_u8 { "mim_concat_bytes_own" } else { "mim_std_concat_own" };
        let cf = self.module.get_function(cname).unwrap_or_else(|| self.module.add_function(cname, self.ptr.fn_type(&[self.ptr.into(), self.ptr.into()], false), Some(inkwell::module::Linkage::External)));
        let l = self.b.build_call(cf, &[p.into(), ys.into()], "").s()?.try_as_basic_value().basic().unwrap().into_pointer_value();
        let (n2, r2) = self.reg_header(l)?;
        let slow_end = self.b.get_insert_block().unwrap();
        self.b.build_unconditional_branch(done).s()?;
        self.b.position_at_end(done);
        let pp = self.b.build_phi(self.ptr, "list").s()?;
        pp.add_incoming(&[(&p, here_end), (&l, slow_end)]);
        let np = self.b.build_phi(i64t, "len").s()?;
        np.add_incoming(&[(&total, here_end), (&n2, slow_end)]);
        let rp = self.b.build_phi(i64t, "room").s()?;
        rp.add_incoming(&[(&room, here_end), (&r2, slow_end)]);
        Ok((pp.as_basic_value().into_pointer_value(), np.as_basic_value().into_int_value(), rp.as_basic_value().into_int_value()))
    }

    /// `put(xs, i, x)` on a list of i64 only the loop holds
    /// (parts_held_lists): stored in place when `i` is in range (`pre`: as
    /// reg_index's), else the runtime's, which stops the program.
    fn held_put(&mut self, p: PointerValue<'ctx>, i: IntValue<'ctx>, x: BasicValueEnum<'ctx>, pre: Option<IntValue<'ctx>>) -> R<PointerValue<'ctx>> {
        let i64t = self.ctx.i64_type();
        let i32t = self.ctx.i32_type();
        let f = self.cur_fn.ok_or("internal compiler error: put outside a function")?;
        let here = self.ctx.append_basic_block(f, "put_here");
        let bad = self.ctx.append_basic_block(f, "put_bad");
        self.pre_checked(pre, here)?;
        let len = self.b.build_load(i64t, self.b.build_struct_gep(self.val_ty(), p, 3, "").s()?, "len").s()?;
        self.tbaa(len, "header")?;
        let ok = self.b.build_int_compare(inkwell::IntPredicate::ULT, i, len.into_int_value(), "").s()?;
        self.b.build_conditional_branch(ok, here, bad).s()?;
        self.b.position_at_end(bad);
        match x {
            BasicValueEnum::FloatValue(xf) => self.rt_f64_fn("mim_put_f64_own", p, Some(i), xf)?,
            _ => self.rt_list_fn("mim_put_i64_own", &[p.into(), i.into(), x.into()])?,
        };
        self.b.build_unreachable().s()?;
        self.b.position_at_end(here);
        let data = unsafe { self.b.build_in_bounds_gep(self.val_ty(), p, &[i32t.const_int(1, false)], "data").s()? };
        let at = unsafe { self.b.build_in_bounds_gep(x.get_type(), data, &[i], "").s()? };
        let st = self.b.build_store(at, x).s()?;
        self.tbaa(st, "elem")?;
        Ok(p)
    }

    /// `push(xs, x)` on a list of i64 only the loop holds: stored here when
    /// it has room, else the runtime's (which grows it).
    fn held_push(&mut self, p: PointerValue<'ctx>, x: BasicValueEnum<'ctx>) -> R<PointerValue<'ctx>> {
        let i64t = self.ctx.i64_type();
        let i32t = self.ctx.i32_type();
        let hdr = self.val_ty();
        let lenp = self.b.build_struct_gep(hdr, p, 3, "").s()?;
        let (len, room) = self.reg_header(p)?;
        let n = self.b.build_int_add(len, i64t.const_int(1, false), "").s()?;
        let need = self.b.build_int_mul(n, i64t.const_int(8, false), "").s()?;
        let fits = self.b.build_int_compare(inkwell::IntPredicate::ULE, need, room, "").s()?;
        let f = self.cur_fn.ok_or("internal compiler error: push outside a function")?;
        let here = self.ctx.append_basic_block(f, "push_here");
        let slow = self.ctx.append_basic_block(f, "push_grow");
        let done = self.ctx.append_basic_block(f, "push_done");
        self.b.build_conditional_branch(fits, here, slow).s()?;
        self.b.position_at_end(here);
        let data = unsafe { self.b.build_in_bounds_gep(hdr, p, &[i32t.const_int(1, false)], "data").s()? };
        let at = unsafe { self.b.build_in_bounds_gep(x.get_type(), data, &[len], "").s()? };
        let st = self.b.build_store(at, x).s()?;
        self.tbaa(st, "elem")?;
        let st = self.b.build_store(lenp, n).s()?;
        self.tbaa(st, "header")?;
        let here_end = self.b.get_insert_block().unwrap();
        self.b.build_unconditional_branch(done).s()?;
        self.b.position_at_end(slow);
        let r = match x {
            BasicValueEnum::FloatValue(xf) => self.rt_f64_fn("mim_push_f64_own", p, None, xf)?,
            _ => {
                let pf = self.module.get_function("mim_push_i64_own").unwrap_or_else(|| self.module.add_function("mim_push_i64_own", self.ptr.fn_type(&[self.ptr.into(), i64t.into()], false), Some(inkwell::module::Linkage::External)));
                self.b.build_call(pf, &[p.into(), x.into()], "").s()?.try_as_basic_value().basic().unwrap().into_pointer_value()
            }
        };
        let slow_end = self.b.get_insert_block().unwrap();
        self.b.build_unconditional_branch(done).s()?;
        self.b.position_at_end(done);
        let phi = self.b.build_phi(self.ptr, "list").s()?;
        phi.add_incoming(&[(&p, here_end), (&r, slow_end)]);
        Ok(phi.as_basic_value().into_pointer_value())
    }

    /// `put(xs, i, x)` on a list kept in registers: stored in place when `i`
    /// is in range, else the runtime's (which stops the program).
    /// `pre`: as reg_index's.
    fn reg_put(&mut self, (p, len, room): (PointerValue<'ctx>, IntValue<'ctx>, IntValue<'ctx>), i: IntValue<'ctx>, x: IntValue<'ctx>, pre: Option<IntValue<'ctx>>) -> R<(PointerValue<'ctx>, IntValue<'ctx>, IntValue<'ctx>)> {
        let i64t = self.ctx.i64_type();
        let i32t = self.ctx.i32_type();
        let f = self.cur_fn.ok_or("internal compiler error: put outside a function")?;
        let here = self.ctx.append_basic_block(f, "put_here");
        let bad = self.ctx.append_basic_block(f, "put_bad");
        self.pre_checked(pre, here)?;
        let ok = self.b.build_int_compare(inkwell::IntPredicate::ULT, i, len, "").s()?;
        // (onto a list of bytes, a byte; anything else stops the program)
        let ok = self.reg_fits_bytes(ok, &[x], None)?;
        self.b.build_conditional_branch(ok, here, bad).s()?;
        self.b.position_at_end(bad);
        self.reg_sync(p, len)?;
        self.rt_list_fn(if self.reg_u8 { "mim_put_u8_fail" } else { "mim_put_i64_own" }, &[p.into(), i.into(), x.into()])?;
        self.b.build_unreachable().s()?;
        self.b.position_at_end(here);
        let data = unsafe { self.b.build_in_bounds_gep(self.val_ty(), p, &[i32t.const_int(1, false)], "data").s()? };
        self.reg_store_el(data, i, x)?;
        let _ = i64t;
        Ok((p, len, room))
    }

    /// An IR loop instruction (not one keeping a record's fields in
    /// registers with `extra` numbers): its last state.
    pub(crate) fn ir_loop_inst(&mut self, f: &Function, i: &mimic_ir::Inst, ty: Ty, vals: &mut Vec<Option<V<'ctx>>>) -> R<V<'ctx>> {
        let get = |vals: &Vec<Option<V<'ctx>>>, v: mimic_ir::Val| vals[v.0 as usize].ok_or_else(|| format!("internal compiler error: IR value {v} has no LLVM value"));
        let Op::Loop { init, var, count, index, done, step, moved, extra } = &i.op else { return Err("internal compiler error: not a loop".into()) };
        self.loop_open(*var, *index, *count, done.as_ref(), step)?;
        self.ir_index = *index;
        self.loop_ranges(i.ty, *init, *var, *count, *index, done.as_ref(), step);
        let ex = extra.iter().map(|x| get(vals, *x)).collect::<R<Vec<_>>>()?;
        let init_v = *init;
        let (init, count) = (get(vals, *init)?, count.map(|c| get(vals, c)).transpose()?);
        // a state on the heap: the loop holds a reference of its
        // own (the first state handed over, or retained)
        let init = match init {
            V::P(p, true) if !moved => self.own(V::P(p, false))?,
            V::P(p, false) => self.own(V::P(p, false))?,
            x => x,
        };
        let rec = match i.ty {
            mimic_ir::Ty::Rec(Ty::Obj(t)) if self.in_place_ok() && mimic_ir::reg_loops().1 && mimic_ir::record_in_registers(*var, i.ty, done.as_ref(), step) => self.reg_fields(mimic_check::types::obj_tid(t)),
            _ => None,
        };
        let v = if let Some(kinds) = rec {
            let mimic_ir::Ty::Rec(Ty::Obj(t)) = i.ty else { unreachable!() };
            // (its first list in a stack block of its own when the loop's
            // record stays in the function, escape.rs)
            let stack = match self.stack_of(f, i.dst) {
                Some(cap) => Some((self.block_of(f, i.dst, cap)?, cap)),
                None => None,
            };
            // (started from a record not made: the last one not made either)
            let seed = self.ir_seeds.remove(&init_v.0);
            let unmade = seed.is_some();
            let (v, last) = self.ir_loop_rec(f, mimic_check::types::obj_tid(t), kinds, init, None, seed, stack, &ex, *var, count, done.as_ref(), step, vals)?;
            if unmade {
                self.ir_unmade.insert(i.dst.0, last);
                self.null()
            } else {
                v
            }
        } else if !extra.is_empty() {
            return Err("internal compiler error: a loop carrying numbers not kept in registers".into());
        } else if self.in_place_ok() && mimic_ir::reg_loops().0 && mimic_ir::list_in_registers(*var, i.ty, done.as_ref(), step) {
            // (inside a loop keeping the list in registers
            // itself: handed those, giving them back)
            let from = self.reg_lists.get(&init_v.0).copied().filter(|_| *moved);
            // (grown from a list made here, staying in the function:
            // in a stack block of its own when it fits, escape.rs)
            let stack = match self.stack_of(f, i.dst) {
                Some(cap) => Some((self.block_of(f, i.dst, cap)?, cap)),
                None => None,
            };
            // (a list of bytes: its elements a byte each, `reg_u8`)
            let bytes = matches!(i.ty, mimic_ir::Ty::List(Ty::Arr(El::U8, 0)));
            let stack = stack.filter(|_| !bytes);
            let (v, regs) = self.ir_loop_regs(f, init, *var, count, done.as_ref(), step, vals, from, stack, bytes)?;
            if from.is_some() {
                self.reg_lists.insert(i.dst.0, regs);
                if bytes {
                    self.reg_bytes.insert(i.dst.0);
                }
            }
            v
        } else {
            self.ir_loop(f, ty, matches!(i.ty, mimic_ir::Ty::Parts(_)), init, *var, count, done.as_ref(), step, vals)?
        };
        self.loop_close();
        Ok(v)
    }

    /// A loop over a state (evolve, settle): the state a phi of its type;
    /// `done`, when there is one, asked before each step, as the runtime
    /// asks it; a count below zero stops the program, as evolve does.
    #[allow(clippy::too_many_arguments)]
    /// `parts`: a state of [`mimic_ir::Ty::Parts`] (a struct of its parts,
    /// those on the heap owned by the loop and given to its step).
    fn ir_loop(&mut self, f: &Function, ty: Ty, parts_state: bool, init: V<'ctx>, var: mimic_ir::Val, count: Option<V<'ctx>>, done: Option<&Region>, step: &Region, vals: &mut Vec<Option<V<'ctx>>>) -> R<V<'ctx>> {
        let i64t = self.ctx.i64_type();
        let mut x0 = if parts_state { init } else { self.as_ty(init, ty, "loop state")? };
        // lists of the state only the loop holds while it runs: made held
        // once here (copied if shared), then changed with no question of
        // who else holds them; checked against a count by the length they
        // start with (see reg_count_check)
        if let (V::R(mut sv, rt), Ty::Tup(t)) = (x0, ty)
            && parts_state
            && self.in_place_ok()
            && mimic_ir::reg_loops().0
        {
            let elems = mimic_check::types::tuple_elems(t);
            let held = mimic_ir::parts_held_lists(var, &elems, done, step);
            let mut regs = Vec::new();
            let mut held_here = Vec::new();
            for (k, chain) in held {
                let p = self.b.build_extract_value(sv, k, "").s()?.into_pointer_value();
                let own = if elems.get(k as usize) == Some(&Ty::Arr(El::F64, 0)) { "mim_own_f64" } else { "mim_own_i64" };
                let p = self.rt_list_fn(own, &[p.into()])?;
                let (len0, _) = self.reg_header(p)?;
                sv = self.b.build_insert_value(sv, p, k, "").s()?.into_struct_value();
                held_here.extend(chain.iter().map(|c| c.0));
                regs.push((chain.iter().map(|c| c.0).collect(), len0));
            }
            x0 = V::R(sv, rt);
            let b = self.b.get_insert_block().ok_or("internal compiler error: no block")?;
            if let Some(top) = self.ir_loops.open.last_mut() {
                top.reg.extend(regs.into_iter().map(|(c, l)| (c, l, b)));
            }
            self.ir_loops.held.extend(held_here);
        }
        // a list of f64 only the loop holds while it runs: the same
        if let V::P(p, true) = x0
            && ty == Ty::Arr(El::F64, 0)
            && self.in_place_ok()
            && mimic_ir::reg_loops().0
            && let Some(chain) = mimic_ir::list_held_chain(var, done, step)
        {
            let p = self.rt_list_fn("mim_own_f64", &[p.into()])?;
            let (len0, _) = self.reg_header(p)?;
            x0 = V::P(p, true);
            let b = self.b.get_insert_block().ok_or("internal compiler error: no block")?;
            let vs: std::collections::HashSet<u32> = chain.iter().map(|c| c.0).collect();
            self.ir_loops.held.extend(vs.iter().copied());
            if let Some(top) = self.ir_loops.open.last_mut() {
                top.reg.push((vs, len0, b));
            }
        }
        // (a state holding lists on the heap: numbers, and lists of a
        // few numbers kept in registers, make no lists)
        let spares = matches!(ty, Ty::Arr(..)) || (matches!(ty, Ty::Obj(_)) && self.flat(ty).is_none());
        if spares {
            self.loop_spares(true)?;
        }
        let count_flag = self.count_loop()?;
        let n = match count {
            Some(c) => {
                let n = self.to_i64(c)?;
                let neg = self.b.build_int_compare(inkwell::IntPredicate::SLT, n, i64t.const_zero(), "").s()?;
                self.panic_if(neg, "evolve: the number of steps cannot be negative")?;
                Some(n)
            }
            None => None,
        };
        let fun = self.cur_fn.ok_or("internal compiler error: a loop outside a function")?;
        let pre = self.b.get_insert_block().unwrap();
        let head = self.ctx.append_basic_block(fun, "loop");
        let body = self.ctx.append_basic_block(fun, "loop_step");
        let out = self.ctx.append_basic_block(fun, "loop_done");
        self.b.build_unconditional_branch(head).s()?;
        self.b.position_at_end(head);
        // (a tuple in registers: a phi per part, put together after them)
        let rt: inkwell::types::BasicTypeEnum<'ctx> = match x0 {
            V::R(sv, _) if parts_state => sv.get_type().into(),
            _ => self.repr(ty),
        };
        let parts: Vec<inkwell::values::PhiValue<'ctx>> = match rt {
            inkwell::types::BasicTypeEnum::StructType(st) => (0..st.count_fields()).map(|k| self.b.build_phi(st.get_field_type_at_index(k).unwrap(), "state_part").s()).collect::<R<Vec<_>>>()?,
            _ => Vec::new(),
        };
        if let inkwell::types::BasicTypeEnum::StructType(st) = rt
            && st.get_field_types().iter().any(|t| t.is_array_type())
            && let Some(top) = self.ir_loops.open.last_mut()
        {
            top.arrays = true;
        }
        let xp = if parts.is_empty() { Some(self.b.build_phi(rt, "state").s()?) } else { None };
        let ip = match n {
            Some(_) => Some(self.b.build_phi(i64t, "i").s()?),
            None => None,
        };
        // (the step's index: the counter itself)
        if let (Some(k), Some(ip)) = (self.ir_index.take(), ip) {
            vals[k.0 as usize] = Some(V::I(ip.as_basic_value().into_int_value()));
        }
        let state = match xp {
            Some(xp) => xp.as_basic_value(),
            None => {
                let inkwell::types::BasicTypeEnum::StructType(st) = rt else { unreachable!() };
                let mut out = st.get_undef();
                for (k, phi) in parts.iter().enumerate() {
                    out = self.b.build_insert_value(out, phi.as_basic_value(), k as u32, "").s()?.into_struct_value();
                }
                out.into()
            }
        };
        // (on the heap: owned, given to the step; lent to `done`)
        let cur = if parts_state { V::R(state.into_struct_value(), ty) } else { self.val_of(state, ty, true) };
        let lent = match cur {
            V::P(p, _) => V::P(p, false),
            x => x,
        };
        vals[var.0 as usize] = Some(lent);
        // a loop that can `break` or `return` (a part of its state set
        // where it does, asked first by `done`): the step leaves the loop
        // there and then, and `done` asks only the condition (as the old
        // path made it: LLVM keeps the exit a branch of its own)
        let (brk, brk_at) = match (n, done, parts.len()) {
            (None, Some(d), k) if k > 1 => breaks_as(d, var, k as u32).map_or((None, 0), |(r, j)| (Some(r), j)),
            _ => (None, 0),
        };
        let stop = match (n, done) {
            (Some(n), _) => {
                let i = ip.unwrap().as_basic_value().into_int_value();
                self.b.build_int_compare(inkwell::IntPredicate::SGE, i, n, "").s()?
            }
            (None, Some(d)) if brk.is_some() => {
                for i in &d.insts[..d.insts.len() - 1] {
                    self.ir_one(f, d, i, vals)?;
                }
                let v = self.ir_region(f, brk.unwrap(), vals)?;
                self.truth(v)?
            }
            (None, Some(d)) => {
                let v = self.ir_region(f, d, vals)?;
                self.truth(v)?
            }
            (None, None) => return Err("internal compiler error: a loop with no end".into()),
        };
        let test = self.b.get_insert_block().unwrap();
        self.b.build_conditional_branch(stop, out, body).s()?;
        self.b.position_at_end(body);
        vals[var.0 as usize] = Some(cur);
        self.step_ranges(var);
        let counted = self.count_step(count_flag)?;
        let next = self.ir_region(f, step, vals)?;
        let next = if parts_state { next } else { self.as_ty(next, ty, "loop state")? };
        self.count_step_end(counted)?;
        let latch = self.b.get_insert_block().unwrap();
        if let Some(ip) = ip {
            let i = ip.as_basic_value().into_int_value();
            let i1 = self.b.build_int_add(i, i64t.const_int(1, false), "").s()?;
            ip.add_incoming(&[(&i64t.const_zero(), pre), (&i1, latch)]);
        }
        match xp {
            Some(xp) => xp.add_incoming(&[(&self.basic(x0), pre), (&self.basic(next), latch)]),
            None => {
                let (a, b) = (self.basic(x0).into_struct_value(), self.basic(next).into_struct_value());
                for (k, phi) in parts.iter().enumerate() {
                    let x = self.extract_at(a, k as u32, pre)?;
                    let y = self.b.build_extract_value(b, k as u32, "").s()?;
                    phi.add_incoming(&[(&x, pre), (&y, latch)]);
                }
            }
        }
        if brk.is_some() {
            let b = self.basic(next).into_struct_value();
            let broke = self.b.build_extract_value(b, brk_at, "broke").s()?.into_int_value();
            self.b.build_conditional_branch(broke, out, head).s()?;
        } else {
            self.b.build_unconditional_branch(head).s()?;
        }
        // the exit after the step's blocks, as the old path laid it out
        // (made before them, it sat between the test and the step, and
        // sieve's crossing-out loop ran 8% slower on Linux)
        if let Some(last) = fun.get_last_basic_block()
            && last != out
        {
            out.move_after(last).map_err(|_| "internal compiler error: loop exit")?;
        }
        self.b.position_at_end(out);
        if spares {
            self.loop_spares(false)?;
        }
        // (left from the test or where it broke: the state of either)
        if brk.is_some() {
            let (a, b) = (self.basic(cur).into_struct_value(), self.basic(next).into_struct_value());
            let inkwell::types::BasicTypeEnum::StructType(st) = rt else { unreachable!() };
            let mut phis = Vec::new();
            for k in 0..parts.len() {
                phis.push(self.b.build_phi(st.get_field_type_at_index(k as u32).unwrap(), "left_part").s()?);
            }
            let mut v = st.get_undef();
            for (k, phi) in phis.iter().enumerate() {
                let x = self.extract_at(a, k as u32, test)?;
                let y = self.extract_at(b, k as u32, latch)?;
                phi.add_incoming(&[(&x, test), (&y, latch)]);
                v = self.b.build_insert_value(v, phi.as_basic_value(), k as u32, "").s()?.into_struct_value();
            }
            return Ok(if parts_state { V::R(v, ty) } else { self.val_of(v.into(), ty, false) });
        }
        Ok(cur)
    }

    /// A loop over a list of i64 kept in registers (see
    /// mimic_ir::list_in_registers): the list made held once and of i64
    /// before it, then its pointer, length and room phis of their own, so a
    /// step reads no header and checks no count; the length written back
    /// into the header when the loop ends.
    #[allow(clippy::too_many_arguments)]
    /// `stack`: the elements of the loop's stack block (escape.rs), when
    /// it has one.
    fn ir_loop_regs(&mut self, f: &Function, init: V<'ctx>, var: mimic_ir::Val, count: Option<V<'ctx>>, done: Option<&Region>, step: &Region, vals: &mut Vec<Option<V<'ctx>>>, from: Option<RegList<'ctx>>, stack: Option<(PointerValue<'ctx>, u64)>, bytes: bool) -> R<(V<'ctx>, RegList<'ctx>)> {
        let i64t = self.ctx.i64_type();
        // the numbers the loop adds in all: its count times a step's pushes
        let extra = match (count, mimic_ir::loop_growth(var, step)) {
            (Some(c), Some(g)) => {
                let c = self.to_i64(c)?;
                Some(self.b.build_int_mul(c, i64t.const_int(g, false), "extra").s()?)
            }
            _ => None,
        };
        let (x0, len0, room0) = match (from, stack, extra) {
            (Some(t), _, _) => t,
            (None, Some((buf, cap)), Some(extra)) => self.loop_regs_start(init, buf, cap, extra, false)?,
            (None, _, _) => self.reg_bytes_if(bytes, |cg| cg.loop_regs_heap(init, extra))?,
        };
        let count_flag = self.count_loop()?;
        let n = match count {
            Some(c) => {
                let n = self.to_i64(c)?;
                let neg = self.b.build_int_compare(inkwell::IntPredicate::SLT, n, i64t.const_zero(), "").s()?;
                self.panic_if(neg, "evolve: the number of steps cannot be negative")?;
                Some(n)
            }
            None => None,
        };
        let fun = self.cur_fn.ok_or("internal compiler error: a loop outside a function")?;
        let pre = self.b.get_insert_block().unwrap();
        // (the list's values in the step, a change of the last each, as
        // mimic_ir::list_in_registers walks them: checked against the
        // loop's count by the length it starts with)
        if let Some(top) = self.ir_loops.open.last_mut() {
            let mut chain: std::collections::HashSet<u32> = std::iter::once(var.0).collect();
            let mut cur = var;
            for i in &step.insts {
                match &i.op {
                    Op::Push { list, .. } | Op::Put { list, .. } | Op::Concat { list, .. } if *list == cur => cur = i.dst,
                    Op::Loop { init, .. } if *init == cur => cur = i.dst,
                    _ => continue,
                }
                chain.insert(cur.0);
            }
            top.reg = vec![(chain, len0, pre)];
        }
        let head = self.ctx.append_basic_block(fun, "loop");
        let body = self.ctx.append_basic_block(fun, "loop_step");
        let out = self.ctx.append_basic_block(fun, "loop_done");
        self.b.build_unconditional_branch(head).s()?;
        self.b.position_at_end(head);
        let pp = self.b.build_phi(self.ptr, "state").s()?;
        let lp = self.b.build_phi(i64t, "len").s()?;
        let rp = self.b.build_phi(i64t, "room").s()?;
        let ip = match n {
            Some(_) => Some(self.b.build_phi(i64t, "i").s()?),
            None => None,
        };
        // (the step's index: the counter itself)
        if let (Some(k), Some(ip)) = (self.ir_index.take(), ip) {
            vals[k.0 as usize] = Some(V::I(ip.as_basic_value().into_int_value()));
        }
        let (p, len) = (pp.as_basic_value().into_pointer_value(), lp.as_basic_value().into_int_value());
        // (the values kept in registers are this loop's alone: forgotten
        // after it, as IR values are numbered afresh in each function)
        let before: std::collections::HashSet<u32> = self.reg_lists.keys().copied().collect();
        self.reg_lists.insert(var.0, (p, len, rp.as_basic_value().into_int_value()));
        if bytes {
            self.reg_bytes.insert(var.0);
        }
        vals[var.0 as usize] = Some(V::P(p, false));
        let stop = match (n, done) {
            (Some(n), _) => {
                let i = ip.unwrap().as_basic_value().into_int_value();
                self.b.build_int_compare(inkwell::IntPredicate::SGE, i, n, "").s()?
            }
            (None, Some(d)) => {
                let v = self.ir_region(f, d, vals)?;
                self.truth(v)?
            }
            (None, None) => return Err("internal compiler error: a loop with no end".into()),
        };
        self.b.build_conditional_branch(stop, out, body).s()?;
        self.b.position_at_end(body);
        vals[var.0 as usize] = Some(V::P(p, true));
        let counted = self.count_step(count_flag)?;
        self.ir_region(f, step, vals)?;
        let next = step.result.and_then(|r| self.reg_lists.get(&r.0).copied()).ok_or("internal compiler error: a list loop's step gives no list")?;
        self.count_step_end(counted)?;
        let latch = self.b.get_insert_block().unwrap();
        if let Some(ip) = ip {
            let i = ip.as_basic_value().into_int_value();
            let i1 = self.b.build_int_add(i, i64t.const_int(1, false), "").s()?;
            ip.add_incoming(&[(&i64t.const_zero(), pre), (&i1, latch)]);
        }
        self.b.build_unconditional_branch(head).s()?;
        pp.add_incoming(&[(&x0, pre), (&next.0, latch)]);
        lp.add_incoming(&[(&len0, pre), (&next.1, latch)]);
        rp.add_incoming(&[(&room0, pre), (&next.2, latch)]);
        if let Some(last) = fun.get_last_basic_block()
            && last != out
        {
            out.move_after(last).map_err(|_| "internal compiler error: loop exit")?;
        }
        self.b.position_at_end(out);
        // (registers handed in go back to the loop that keeps them; else
        // the length is written back)
        if from.is_none() {
            self.reg_sync(p, len)?;
        }
        self.reg_lists.retain(|k, _| before.contains(k));
        self.reg_bytes.retain(|k| before.contains(k));
        Ok((V::P(p, true), (p, len, rp.as_basic_value().into_int_value())))
    }

    /// The elements of the block value `v` of `f` is made in, when it has
    /// one: on this function's stack (escape.rs), or, in the `.into`
    /// version, the list it gives in its caller's block.
    pub(crate) fn stack_of(&self, f: &Function, v: mimic_ir::Val) -> Option<u64> {
        match f.ret_block {
            Some((r, cap)) if r == v && self.into_buf.is_some() => Some(cap),
            _ => f.stack.iter().find(|s| s.0 == v).map(|s| s.1),
        }
    }

    /// That block: the caller's (the `.into` version's last parameter) or
    /// a stack block of this function.
    pub(crate) fn block_of(&self, f: &Function, v: mimic_ir::Val, cap: u64) -> R<PointerValue<'ctx>> {
        match (f.ret_block, self.into_buf) {
            (Some((r, _)), Some(buf)) if r == v => Ok(buf),
            _ => self.stack_block(cap),
        }
    }

    /// A list loop's first state on the heap, held once and of i64, with
    /// room for the `extra` numbers its steps add when known (reserved
    /// once, not doubled step by step): its pointer, length and room.
    fn loop_regs_heap(&mut self, init: V<'ctx>, extra: Option<IntValue<'ctx>>) -> R<RegList<'ctx>> {
        let V::P(x0, _) = self.boxed(init)? else { return Err("internal compiler error: a list loop's state not on the heap".into()) };
        let mut x0 = self.rt_list_fn(if self.reg_u8 { "mim_own_u8" } else { "mim_own_i64" }, &[x0.into()])?;
        if let Some(e) = extra
            && self.heap_ok()
        {
            let r = self.call_rt_ptr("mim_reserve_own", &[x0.into(), e.into()])?;
            x0 = self.basic(r).into_pointer_value();
        }
        let (len0, room0) = self.reg_header(x0)?;
        Ok((x0, len0, room0))
    }

    /// A list loop's first state in its stack block of `cap` numbers when
    /// it and the `extra` numbers the steps add fit (the first list, made
    /// in this function of i64, escape.rs, copied in and let go), else on
    /// the heap as [`Cg::loop_regs_heap`]. A push past the block (a guess
    /// of a count known only when running) goes to the heap as any push
    /// past a list's room: the block's count is immortal, so its first
    /// push past it copies.
    /// `checked`: the list may be any list of i64 (a record's field): one
    /// held as i64 elements in one dimension is copied in, else (none, of
    /// other numbers, of rows) it goes to the heap.
    fn loop_regs_start(&mut self, init: V<'ctx>, buf: PointerValue<'ctx>, cap: u64, extra: IntValue<'ctx>, checked: bool) -> R<RegList<'ctx>> {
        let i64t = self.ctx.i64_type();
        let fun = self.cur_fn.ok_or("internal compiler error: a loop outside a function")?;
        let (here, heap, done) = (self.ctx.append_basic_block(fun, "loop_stack"), self.ctx.append_basic_block(fun, "loop_heap"), self.ctx.append_basic_block(fun, "loop_start"));
        if checked && let V::P(p, _) = init {
            let (some, chk) = (self.ctx.append_basic_block(fun, "loop_stack_some"), self.ctx.append_basic_block(fun, "loop_stack_check"));
            let none = self.b.build_is_null(p, "").s()?;
            self.b.build_conditional_branch(none, heap, some).s()?;
            self.b.position_at_end(some);
            let i32t = self.ctx.i32_type();
            let dt = self.b.build_load(i32t, self.b.build_struct_gep(self.val_ty(), p, 1, "").s()?, "dtype").s()?.into_int_value();
            let rank = self.b.build_load(i32t, self.b.build_struct_gep(self.val_ty(), p, 2, "").s()?, "rank").s()?.into_int_value();
            let is_i64 = self.b.build_int_compare(inkwell::IntPredicate::EQ, dt, i32t.const_zero(), "").s()?;
            let one = self.b.build_int_compare(inkwell::IntPredicate::EQ, rank, i32t.const_int(1, false), "").s()?;
            let ok = self.b.build_and(is_i64, one, "").s()?;
            self.b.build_conditional_branch(ok, chk, heap).s()?;
            self.b.position_at_end(chk);
        }
        let len0 = match init {
            V::A(a, _) => i64t.const_int(a.get_type().len() as u64, false),
            V::P(p, _) => {
                let l = self.b.build_load(i64t, self.b.build_struct_gep(self.val_ty(), p, 3, "").s()?, "len").s()?;
                self.tbaa(l, "header")?;
                l.into_int_value()
            }
            _ => return Err("internal compiler error: a list loop's state not a list".into()),
        };
        let need = self.b.build_int_add(len0, extra, "").s()?;
        let fits = self.b.build_int_compare(inkwell::IntPredicate::ULE, need, i64t.const_int(cap, false), "fits").s()?;
        self.b.build_conditional_branch(fits, here, heap).s()?;
        self.b.position_at_end(here);
        self.stack_header(&self.b, buf, 0, len0)?;
        let data = self.data_of(V::P(buf, true))?.into_pointer_value();
        match init {
            V::A(a, el) => {
                for j in 0..a.get_type().len() {
                    let x = self.to_i64(self.elem_at(a, el, j)?)?;
                    let at = unsafe { self.b.build_in_bounds_gep(i64t, data, &[i64t.const_int(j as u64, false)], "").s()? };
                    let st = self.b.build_store(at, x).s()?;
                    self.tbaa(st, "elem")?;
                }
            }
            V::P(p, owned) => {
                let from = self.data_of(V::P(p, owned))?.into_pointer_value();
                let bytes = self.b.build_int_mul(len0, i64t.const_int(8, false), "").s()?;
                self.b.build_memcpy(data, 8, from, 8, bytes).map_err(|e| e.to_string())?;
                self.drop_tmp(V::P(p, true))?;
            }
            _ => unreachable!(),
        }
        let room = i64t.const_int(cap * 8, false);
        let here_end = self.b.get_insert_block().unwrap();
        self.b.build_unconditional_branch(done).s()?;
        self.b.position_at_end(heap);
        let (hp, hl, hr) = self.loop_regs_heap(init, Some(extra))?;
        let heap_end = self.b.get_insert_block().unwrap();
        self.b.build_unconditional_branch(done).s()?;
        self.b.position_at_end(done);
        let pp = self.b.build_phi(self.ptr, "state").s()?;
        pp.add_incoming(&[(&buf, here_end), (&hp, heap_end)]);
        let lp = self.b.build_phi(i64t, "len").s()?;
        lp.add_incoming(&[(&len0, here_end), (&hl, heap_end)]);
        let rp = self.b.build_phi(i64t, "room").s()?;
        rp.add_incoming(&[(&room, here_end), (&hr, heap_end)]);
        Ok((pp.as_basic_value().into_pointer_value(), lp.as_basic_value().into_int_value(), rp.as_basic_value().into_int_value()))
    }

    /// The fields of record `tid` when each can be a loop variable of its
    /// own: a number the record stores raw, or a list of i64.
    fn reg_fields(&self, tid: usize) -> Option<Vec<RegKind>> {
        let td = &self.p.types[tid];
        let mimic_syntax::ast::TypeKind::Record(fs) = &td.decl.kind else { return None };
        let tys: Vec<Ty> = fs.iter().map(|f| mimic_check::types::ann_in(self.p, td.module, &f.1).unwrap_or(Ty::Dyn)).collect();
        let mut out = Vec::new();
        for (k, t) in tys.iter().enumerate() {
            out.push(match self.raw_field(tid, None, k) {
                Some(el) => RegKind::Num(el, *t),
                // (or of bytes: `reg_u8` while it is changed; only one the
                // compiler proved holds bytes, not one declared `[u8]`,
                // where a `push` of a number that is not a byte makes a
                // list of i64)
                None if *t == Ty::Arr(El::I64, 0) || (*t == Ty::Arr(El::U8, 0) && mimic_check::types::is_byte_field(&fs[k].1)) => RegKind::List,
                None => return None,
            });
        }
        (!out.is_empty()).then_some(out)
    }

    /// A loop over a record kept in registers (see
    /// mimic_ir::record_in_registers): the record made held once before
    /// it and taken apart (its lists taken out, each made held once and of
    /// i64), each field a phi of its own (a list's pointer, length and
    /// room), and the record put back together when the loop ends.
    #[allow(clippy::too_many_arguments)]
    /// `from`: the record already kept in registers (a loop made of a
    /// function calling itself, in a step keeping it so): its fields the
    /// start, the loop's last ones given back in registers. `extra`: the
    /// numbers such a loop carries, as fields after the record's own.
    /// `seed`: the fields of a record not made (`Cg::seed_unmade`), to
    /// start from instead of `init`: no record is made, at the start or
    /// the end (each list's length is written into its header).
    /// `stack`: a block for its first list of i64 (escape.rs: the record
    /// stays in the function), the list copied in when it fits.
    fn ir_loop_rec(&mut self, f: &Function, tid: usize, kinds: Vec<RegKind>, init: V<'ctx>, from: Option<RegRec<'ctx>>, seed: Option<Vec<V<'ctx>>>, mut stack: Option<(PointerValue<'ctx>, u64)>, extra: &[V<'ctx>], var: mimic_ir::Val, count: Option<V<'ctx>>, done: Option<&Region>, step: &Region, vals: &mut Vec<Option<V<'ctx>>>) -> R<(V<'ctx>, RegRec<'ctx>)> {
        let i64t = self.ctx.i64_type();
        let own_n = kinds.len();
        let (shell, mut start) = match &from {
            Some(rr) => (rr.shell, rr.fields[..own_n].to_vec()),
            None if seed.is_some() => (self.ptr.const_null(), Vec::new()),
            None => {
                let V::P(x0, _) = self.boxed(init)? else { return Err("internal compiler error: a record loop's state not on the heap".into()) };
                let V::P(shell, _) = self.call_rt_ptr("mim_obj_unique", &[x0.into()])? else { return Err("internal compiler error: a record not on the heap".into()) };
                (shell, Vec::new())
            }
        };
        for x in extra {
            let t = match x {
                V::F(..) => Ty::F64,
                V::B(..) => Ty::Bool,
                _ => Ty::I64,
            };
            let v = self.as_ty(*x, t, "loop number")?;
            start.push(RegField::Num(self.basic(v), t));
        }
        let extra_start: Vec<RegField<'ctx>> = start.split_off(if from.is_some() { own_n } else { 0 });
        for (k, kind) in kinds.iter().enumerate().filter(|_| from.is_none()) {
            let fp = self.slot_ptr(shell, k)?;
            start.push(match *kind {
                RegKind::Num(el, t) => {
                    let x = match &seed {
                        Some(vs) => vs[k],
                        None => self.load_raw(fp, el)?,
                    };
                    let x = self.as_ty(x, t, "field")?;
                    RegField::Num(self.basic(x), t)
                }
                RegKind::List => {
                    // (the list held: taken from the record, its slot
                    // emptied, or the value given, a reference of its own)
                    let l = match &seed {
                        Some(vs) => match self.own(vs[k])? {
                            V::P(p, _) => p,
                            _ => return Err("internal compiler error: a record's list not on the heap".into()),
                        },
                        None => {
                            let l = self.b.build_load(self.ptr, fp, "field").s()?.into_pointer_value();
                            self.b.build_store(fp, self.ptr.const_null()).s()?;
                            l
                        }
                    };
                    let bytes = self.field_is_bytes(tid, k);
                    let (l, n, room) = match stack.take_if(|_| !bytes) {
                        Some((buf, cap)) => self.loop_regs_start(V::P(l, true), buf, cap, i64t.const_zero(), true)?,
                        None => self.reg_bytes_if(bytes, |cg| {
                            let l = cg.rt_list_fn(if bytes { "mim_own_u8" } else { "mim_own_i64" }, &[l.into()])?;
                            let (n, room) = cg.reg_header(l)?;
                            Ok((l, n, room))
                        })?,
                    };
                    RegField::List(l, n, room)
                }
            });
        }
        start.extend(extra_start);

        let count_flag = self.count_loop()?;
        let n = match count {
            Some(c) => {
                let n = self.to_i64(c)?;
                let neg = self.b.build_int_compare(inkwell::IntPredicate::SLT, n, i64t.const_zero(), "").s()?;
                self.panic_if(neg, "evolve: the number of steps cannot be negative")?;
                Some(n)
            }
            None => None,
        };
        let fun = self.cur_fn.ok_or("internal compiler error: a loop outside a function")?;
        let pre = self.b.get_insert_block().unwrap();
        let head = self.ctx.append_basic_block(fun, "loop");
        let body = self.ctx.append_basic_block(fun, "loop_step");
        let out = self.ctx.append_basic_block(fun, "loop_done");
        self.b.build_unconditional_branch(head).s()?;
        self.b.position_at_end(head);
        let mut phis = Vec::new();
        let mut cur = Vec::new();
        for fl in &start {
            match *fl {
                RegField::Num(x, t) => {
                    let p = self.b.build_phi(x.get_type(), "field").s()?;
                    cur.push(RegField::Num(p.as_basic_value(), t));
                    phis.push(vec![p]);
                }
                RegField::List(..) => {
                    let (pp, lp, rp) = (self.b.build_phi(self.ptr, "list").s()?, self.b.build_phi(i64t, "len").s()?, self.b.build_phi(i64t, "room").s()?);
                    cur.push(RegField::List(pp.as_basic_value().into_pointer_value(), lp.as_basic_value().into_int_value(), rp.as_basic_value().into_int_value()));
                    phis.push(vec![pp, lp, rp]);
                }
            }
        }
        let ip = match n {
            Some(_) => Some(self.b.build_phi(i64t, "i").s()?),
            None => None,
        };
        // (the step's index: the counter itself)
        if let (Some(k), Some(ip)) = (self.ir_index.take(), ip) {
            vals[k.0 as usize] = Some(V::I(ip.as_basic_value().into_int_value()));
        }
        // (the values kept in registers are this loop's alone: forgotten
        // after it, as IR values are numbered afresh in each function)
        let before: std::collections::HashSet<u32> = self.reg_recs.keys().copied().collect();
        let before_lists: std::collections::HashSet<u32> = self.reg_lists.keys().copied().collect();
        self.reg_recs.insert(var.0, RegRec { shell, tid, fields: cur.clone() });
        vals[var.0 as usize] = Some(V::P(shell, false));
        let stop = match (n, done) {
            (Some(n), _) => {
                let i = ip.unwrap().as_basic_value().into_int_value();
                self.b.build_int_compare(inkwell::IntPredicate::SGE, i, n, "").s()?
            }
            (None, Some(d)) => {
                let v = self.ir_region(f, d, vals)?;
                self.truth(v)?
            }
            (None, None) => return Err("internal compiler error: a loop with no end".into()),
        };
        self.b.build_conditional_branch(stop, out, body).s()?;
        self.b.position_at_end(body);
        vals[var.0 as usize] = Some(V::P(shell, true));
        let counted = self.count_step(count_flag)?;
        self.ir_region(f, step, vals)?;
        let next = step.result.and_then(|r| self.reg_recs.get(&r.0).cloned()).ok_or("internal compiler error: a record loop's step gives no record")?;
        self.count_step_end(counted)?;
        let latch = self.b.get_insert_block().unwrap();
        if let Some(ip) = ip {
            let i = ip.as_basic_value().into_int_value();
            let i1 = self.b.build_int_add(i, i64t.const_int(1, false), "").s()?;
            ip.add_incoming(&[(&i64t.const_zero(), pre), (&i1, latch)]);
        }
        self.b.build_unconditional_branch(head).s()?;
        for ((ps, a), b) in phis.iter().zip(&start).zip(&next.fields) {
            match (a, b) {
                (RegField::Num(x0, _), RegField::Num(x1, _)) => ps[0].add_incoming(&[(x0, pre), (x1, latch)]),
                (RegField::List(p0, n0, r0), RegField::List(p1, n1, r1)) => {
                    ps[0].add_incoming(&[(p0, pre), (p1, latch)]);
                    ps[1].add_incoming(&[(n0, pre), (n1, latch)]);
                    ps[2].add_incoming(&[(r0, pre), (r1, latch)]);
                }
                _ => return Err("internal compiler error: a record loop's field changed kind".into()),
            }
        }
        if let Some(last) = fun.get_last_basic_block()
            && last != out
        {
            out.move_after(last).map_err(|_| "internal compiler error: loop exit")?;
        }
        self.b.position_at_end(out);
        // (the numbers carried are the loop's alone)
        let last = RegRec { shell, tid, fields: cur[..own_n].to_vec() };
        // put back together (else given on in registers; or, the record
        // not made, each list's length written)
        if seed.is_some() {
            for fl in &last.fields {
                if let RegField::List(p, n, _) = *fl {
                    self.reg_sync(p, n)?;
                }
            }
        } else if from.is_none() {
            self.reg_store(&last)?;
        }
        self.reg_recs.retain(|k, _| before.contains(k));
        self.reg_lists.retain(|k, _| before_lists.contains(k));
        Ok((V::P(shell, true), last))
    }

    /// Whether the record instruction `i` makes in `r` only starts a loop
    /// keeping it in registers (handed over), whose last record is only
    /// read by field and dropped, at the top of `r`, and whose regions
    /// never need it put together (no expression left to the old path
    /// reads a record there, no loop of a function calling itself): then
    /// neither record is made, the loop starting from the fields' values
    /// and its fields read from its registers after.
    fn seed_unmade(&mut self, r: &Region, i: &mimic_ir::Inst) -> bool {
        let Op::Record { tid, .. } = &i.op else { return false };
        let d = i.dst;
        if r.result == Some(d) || !self.in_place_ok() || !mimic_ir::reg_loops().1 {
            return false;
        }
        let mut lp = None;
        for x in &r.insts {
            if !(x.op.operands().contains(&d) || x.op.regions().iter().any(|g| g.mentions(d))) {
                continue;
            }
            match &x.op {
                Op::Loop { init, var, count, done, step, moved: true, extra, .. }
                    if *init == d
                        && lp.is_none()
                        && *count != Some(d)
                        && extra.is_empty()
                        && !step.mentions(d)
                        && !done.as_ref().is_some_and(|g| g.mentions(d))
                        && matches!(x.ty, mimic_ir::Ty::Rec(Ty::Obj(t)) if mimic_check::types::obj_tid(t) == *tid)
                        && mimic_ir::record_in_registers(*var, x.ty, done.as_ref(), step) =>
                {
                    lp = Some(x)
                }
                _ => return false,
            }
        }
        let Some(l) = lp else { return false };
        let Op::Loop { done, step, .. } = &l.op else { return false };
        fn apart(g: &Region) -> bool {
            g.insts.iter().all(|x| match &x.op {
                Op::Embed { uses, .. } => !uses.iter().any(|u| matches!(u.2, mimic_ir::Ty::Rec(_))),
                Op::Loop { extra, .. } if !extra.is_empty() => false,
                op => op.regions().into_iter().all(apart),
            })
        }
        if self.reg_fields(*tid).is_none() || !done.as_ref().is_none_or(apart) || !apart(step) {
            return false;
        }
        let e = l.dst;
        r.result != Some(e)
            && r.insts.iter().all(|x| match &x.op {
                Op::Field { base, .. } | Op::Drop(base) if *base == e => true,
                op => !op.operands().contains(&e) && !op.regions().iter().any(|g| g.mentions(e)),
            })
    }

    /// A list kept in registers that other code has seen: as it is while
    /// still held once (one load), else a copy held once.
    fn reg_reown(&mut self, p: PointerValue<'ctx>, n: IntValue<'ctx>, room: IntValue<'ctx>) -> R<RegField<'ctx>> {
        let i64t = self.ctx.i64_type();
        let rc = self.b.build_load(i64t, p, "rc").s()?;
        inkwell::values::BasicValue::as_instruction_value(&rc).unwrap().set_atomic_ordering(inkwell::AtomicOrdering::Acquire).map_err(|e| e.to_string())?;
        let once = self.b.build_int_compare(inkwell::IntPredicate::EQ, rc.into_int_value(), i64t.const_int(1, false), "").s()?;
        let f = self.cur_fn.ok_or("internal compiler error: outside a function")?;
        let before = self.b.get_insert_block().unwrap();
        let copy = self.ctx.append_basic_block(f, "reown_copy");
        let done = self.ctx.append_basic_block(f, "reown_done");
        self.b.build_conditional_branch(once, done, copy).s()?;
        self.b.position_at_end(copy);
        let l = self.rt_list_fn(if self.reg_u8 { "mim_own_u8" } else { "mim_own_i64" }, &[p.into()])?;
        let (n2, r2) = self.reg_header(l)?;
        let copy_end = self.b.get_insert_block().unwrap();
        self.b.build_unconditional_branch(done).s()?;
        self.b.position_at_end(done);
        let pp = self.b.build_phi(self.ptr, "list").s()?;
        pp.add_incoming(&[(&p, before), (&l, copy_end)]);
        let np = self.b.build_phi(i64t, "len").s()?;
        np.add_incoming(&[(&n, before), (&n2, copy_end)]);
        let rp = self.b.build_phi(i64t, "room").s()?;
        rp.add_incoming(&[(&room, before), (&r2, copy_end)]);
        Ok(RegField::List(pp.as_basic_value().into_pointer_value(), np.as_basic_value().into_int_value(), rp.as_basic_value().into_int_value()))
    }

    /// The number fields of the record kept in registers `r`, named `name`
    /// in `e`, when `e` reads nothing else of it (every use `name.field`).
    fn number_fields_read(&self, r: &RegRec<'ctx>, name: &str, e: &mimic_syntax::ast::Expr) -> Option<Vec<usize>> {
        use mimic_syntax::ast::ExprKind;
        let mimic_syntax::ast::TypeKind::Record(fs) = &self.p.types[r.tid].decl.kind else { return None };
        let (mut uses, mut ok) = (0usize, true);
        let mut ks = Vec::new();
        e.walk(&mut |x| match &x.kind {
            ExprKind::Path(p) if p.len() == 1 && p[0] == name => uses += 1,
            ExprKind::Field { base, name: field } if matches!(&base.kind, ExprKind::Path(p) if p.len() == 1 && p[0] == name) => {
                match fs.iter().position(|f| f.0 == *field) {
                    Some(k) if matches!(r.fields[k], RegField::Num(..)) => {
                        if !ks.contains(&k) {
                            ks.push(k);
                        }
                        uses = uses.wrapping_sub(1);
                    }
                    _ => ok = false,
                }
            }
            _ => {}
        });
        (ok && uses == 0).then_some(ks)
    }

    /// A record kept in registers written into its record: numbers stored
    /// raw, each list's length into its header and the list into its slot.
    fn reg_store(&mut self, r: &RegRec<'ctx>) -> R<()> {
        // (a loop's carried numbers, after the record's own fields, have no
        // slot)
        let own_n = match &self.p.types[r.tid].decl.kind {
            mimic_syntax::ast::TypeKind::Record(fs) => fs.len(),
            _ => r.fields.len(),
        };
        for (k, fl) in r.fields.iter().enumerate().take(own_n) {
            let fp = self.slot_ptr(r.shell, k)?;
            match *fl {
                RegField::Num(x, t) => {
                    let v = self.val_of(x, t, false);
                    let el = self.raw_field(r.tid, None, k).ok_or("internal compiler error: a field kept in registers not stored raw")?;
                    self.store_raw(fp, v, el)?;
                }
                RegField::List(p, n, _) => {
                    self.reg_sync(p, n)?;
                    self.b.build_store(fp, p).s()?;
                }
            }
        }
        Ok(())
    }

    /// `{ r with … }` of a record kept in registers (handed over): numbers
    /// replaced, a list replaced (the old one released, the new one made
    /// held once and of i64) or changed in registers.
    fn reg_with(&mut self, mut r: RegRec<'ctx>, fields: &[(u32, mimic_ir::Val)], changes: &[(u32, Vec<mimic_ir::Change>)], vals: &[Option<V<'ctx>>]) -> R<RegRec<'ctx>> {
        let get = |v: mimic_ir::Val| vals[v.0 as usize].ok_or_else(|| format!("internal compiler error: IR value {v} has no LLVM value"));
        for (k, x) in fields {
            let k = *k as usize;
            let x = get(*x)?;
            r.fields[k] = match r.fields[k] {
                RegField::Num(_, t) => {
                    let v = self.as_ty(x, t, "field")?;
                    RegField::Num(self.basic(v), t)
                }
                RegField::List(old, ..) => {
                    // (the new list: its own reference, so the old one,
                    // released here, may be it)
                    let V::P(l, _) = self.own(self.boxed(x)?)? else { return Err("internal compiler error: a list field given a value not on the heap".into()) };
                    self.call_rt("mim_release", &[old.into()])?;
                    let bytes = self.field_is_bytes(r.tid, k);
                    let (l, n, room) = self.reg_bytes_if(bytes, |cg| {
                        let l = cg.rt_list_fn(if bytes { "mim_own_u8" } else { "mim_own_i64" }, &[l.into()])?;
                        let (n, room) = cg.reg_header(l)?;
                        Ok((l, n, room))
                    })?;
                    RegField::List(l, n, room)
                }
            };
        }
        for (k, cs) in changes {
            let k = *k as usize;
            let RegField::List(mut p, mut n, mut room) = r.fields[k] else { return Err("internal compiler error: a change of a field not a list".into()) };
            // (a field of bytes: the list's changes as bytes)
            let bytes = self.field_is_bytes(r.tid, k);
            let mut j = 0;
            while j < cs.len() {
                // a run of appends of numbers (`push`es, short lists in
                // registers): one check of the room for all of them
                let mut group: Vec<(Vec<IntValue<'ctx>>, Option<IntValue<'ctx>>)> = Vec::new();
                while j < cs.len() {
                    match &cs[j] {
                        mimic_ir::Change::Push(x) => group.push((vec![self.to_i64(get(*x)?)?], None)),
                        mimic_ir::Change::Concat(ys) if matches!(get(*ys)?, V::A(_, El::I64)) => {
                            let V::A(a, _) = get(*ys)? else { unreachable!() };
                            let mut xs = Vec::new();
                            for q in 0..a.get_type().len() {
                                xs.push(self.to_i64(self.elem_at(a, El::I64, q)?)?);
                            }
                            group.push((xs, None));
                        }
                        mimic_ir::Change::Short(x) => {
                            let (xs, cnt) = self.short_parts(get(*x)?)?;
                            group.push((xs, Some(cnt)));
                        }
                        _ => break,
                    }
                    j += 1;
                }
                if !group.is_empty() {
                    (p, n, room) = self.reg_bytes_if(bytes, |cg| cg.reg_append_group((p, n, room), &group))?;
                    continue;
                }
                let c = &cs[j];
                j += 1;
                (p, n, room) = match c {
                    mimic_ir::Change::Put(i, x) => {
                        let (i, x) = (self.to_i64(get(*i)?)?, self.to_i64(get(*x)?)?);
                        self.reg_bytes_if(bytes, |cg| cg.reg_put((p, n, room), i, x, None))?
                    }
                    mimic_ir::Change::Push(x) => {
                        let x = self.to_i64(get(*x)?)?;
                        self.reg_bytes_if(bytes, |cg| cg.reg_push((p, n, room), x))?
                    }
                    mimic_ir::Change::Concat(ys) => match get(*ys)? {
                        V::A(a, El::I64) => {
                            let mut t = (p, n, room);
                            for j in 0..a.get_type().len() {
                                let x = self.to_i64(self.elem_at(a, El::I64, j)?)?;
                                t = self.reg_bytes_if(bytes, |cg| cg.reg_push(t, x))?;
                            }
                            t
                        }
                        v => {
                            let b = self.boxed(v)?;
                            let t = self.reg_bytes_if(bytes, |cg| cg.reg_concat((p, n, room), cg.basic(b).into_pointer_value()))?;
                            if !matches!(v, V::P(..)) {
                                self.drop_tmp(b)?;
                            }
                            t
                        }
                    },
                    mimic_ir::Change::Short(x) => {
                        let (xs, cnt) = self.short_parts(get(*x)?)?;
                        self.reg_bytes_if(bytes, |cg| cg.reg_short((p, n, room), &xs, cnt))?
                    }
                    mimic_ir::Change::Fill(x, cnt) => {
                        let (x, cnt) = (self.to_i64(get(*x)?)?, self.to_i64(get(*cnt)?)?);
                        self.reg_bytes_if(bytes, |cg| cg.reg_fill((p, n, room), x, cnt))?
                    }
                };
            }
            r.fields[k] = RegField::List(p, n, room);
        }
        Ok(r)
    }

    /// The records kept in registers an `if`'s branches give, merged: a
    /// phi per field (per list: its pointer, length and room).
    fn reg_merge(&mut self, recs: &[(RegRec<'ctx>, inkwell::basic_block::BasicBlock<'ctx>)]) -> R<RegRec<'ctx>> {
        let i64t = self.ctx.i64_type();
        let first = &recs[0].0;
        let mut fields = Vec::new();
        for (k, fl) in first.fields.iter().enumerate() {
            fields.push(match *fl {
                RegField::Num(x, t) => {
                    let p = self.b.build_phi(x.get_type(), "field").s()?;
                    for (r, bb) in recs {
                        let RegField::Num(y, _) = r.fields[k] else { return Err("internal compiler error: branches give fields of other kinds".into()) };
                        p.add_incoming(&[(&y, *bb)]);
                    }
                    RegField::Num(p.as_basic_value(), t)
                }
                RegField::List(..) => {
                    let (pp, lp, rp) = (self.b.build_phi(self.ptr, "list").s()?, self.b.build_phi(i64t, "len").s()?, self.b.build_phi(i64t, "room").s()?);
                    for (r, bb) in recs {
                        let RegField::List(a, b, c) = r.fields[k] else { return Err("internal compiler error: branches give fields of other kinds".into()) };
                        pp.add_incoming(&[(&a, *bb)]);
                        lp.add_incoming(&[(&b, *bb)]);
                        rp.add_incoming(&[(&c, *bb)]);
                    }
                    RegField::List(pp.as_basic_value().into_pointer_value(), lp.as_basic_value().into_int_value(), rp.as_basic_value().into_int_value())
                }
            });
        }
        Ok(RegRec { shell: first.shell, tid: first.tid, fields })
    }

    /// Both arms of an `if` giving a number cheap enough to make both and
    /// pick one, as the old path's `spec_arms`: numbers, arithmetic that
    /// cannot stop the program, and a few elements of lists of numbers made
    /// before the `if`, one at least.
    fn ir_spec_arms(&self, then: &Region, els: &Region) -> bool {
        use mimic_syntax::ast::{BinOp::*, UnOp};
        let (mut ops, mut loads) = (0u32, 0u32);
        for r in [then, els] {
            if r.result.is_none() {
                return false;
            }
            for i in &r.insts {
                if !matches!(i.ty, mimic_ir::Ty::I64 | mimic_ir::Ty::F64 | mimic_ir::Ty::Bool) {
                    return false;
                }
                match &i.op {
                    Op::Int(_) | Op::Float(_) | Op::Bool(_) => {}
                    Op::Bin(Add | Sub | Mul | Eq | Ne | Lt | Le | Gt | Ge | Max | Min | BitAnd | BitOr | BitXor | Shl | Shr | UShr, _, _) => ops += 1,
                    Op::Un(UnOp::Neg | UnOp::Not | UnOp::Abs | UnOp::BitNot, _) => ops += 1,
                    Op::Index(v, _, el, _) if !matches!(el, El::Obj(_) | El::Str | El::Rows(_) | El::Tup(_)) && !self.reg_lists.contains_key(&v.0) && def_in(r, *v).is_none() => loads += 1,
                    _ => return false,
                }
            }
        }
        loads > 0 && loads <= SPEC_LOADS && ops <= SPEC_OPS
    }

    /// `if` of cheap arms (ir_spec_arms): both made, one picked; an element
    /// out of bounds in either goes to the `if` made the usual way (see the
    /// old path's `spec_if`).
    fn ir_spec_if(&mut self, f: &Function, ty: Ty, bit: IntValue<'ctx>, then: &Region, els: &Region, vals: &mut Vec<Option<V<'ctx>>>) -> R<V<'ctx>> {
        let fun = self.cur_fn.ok_or("internal compiler error: `if` outside a function")?;
        let slow = self.ctx.append_basic_block(fun, "spec_slow");
        let merge = self.ctx.append_basic_block(fun, "spec_merge");
        self.spec_slow = Some(slow);
        let both = (|| -> R<(V<'ctx>, V<'ctx>)> {
            let tv = self.ir_region(f, then, vals)?;
            let tv = self.as_ty(tv, ty, "branch value")?;
            let ev = self.ir_region(f, els, vals)?;
            let ev = self.as_ty(ev, ty, "branch value")?;
            Ok((tv, ev))
        })();
        self.spec_slow = None;
        let (tv, ev) = both?;
        let picked = self.b.build_select(bit, self.basic(tv), self.basic(ev), "spec").s()?;
        let mut incoming = vec![(picked, self.b.get_insert_block().unwrap())];
        self.b.build_unconditional_branch(merge).s()?;
        // the usual way
        self.b.position_at_end(slow);
        let then_bb = self.ctx.append_basic_block(fun, "then");
        let else_bb = self.ctx.append_basic_block(fun, "else");
        self.b.build_conditional_branch(bit, then_bb, else_bb).s()?;
        for (bb, region) in [(then_bb, then), (else_bb, els)] {
            self.b.position_at_end(bb);
            let v = self.ir_region(f, region, vals)?;
            let v = self.as_ty(v, ty, "branch value")?;
            incoming.push((self.basic(v), self.b.get_insert_block().unwrap()));
            self.b.build_unconditional_branch(merge).s()?;
        }
        self.b.position_at_end(merge);
        let phi = self.b.build_phi(self.repr(ty), "ifv").s()?;
        for (v, bb) in &incoming {
            phi.add_incoming(&[(v, *bb)]);
        }
        Ok(self.val_of(phi.as_basic_value(), ty, true))
    }

    #[allow(clippy::too_many_arguments)]
    fn ir_if(&mut self, f: &Function, ty: Ty, dst: mimic_ir::Val, (cond_v, cond): (mimic_ir::Val, V<'ctx>), then: &Region, els: &Region, vals: &mut Vec<Option<V<'ctx>>>) -> R<V<'ctx>> {
        // `a and b` / `a or b` (one branch the truth value the left side
        // decides): as the old path makes it, a branch past the right side
        // and a phi, not two arms; LLVM then keeps the branch and sinks
        // what only the right side needs into it (pip computed its edge
        // test on every step once the two arms became selects)
        if ty == Ty::Bool
            && let Some((decided, more)) = match (const_bool(then), const_bool(els)) {
                (None, Some(false)) => Some((false, then)),
                (Some(true), None) => Some((true, els)),
                _ => None,
            }
        {
            let a = self.truth(cond)?;
            let fun = self.cur_fn.ok_or("internal compiler error: `and` outside a function")?;
            let pre = self.b.get_insert_block().unwrap();
            let more_bb = self.ctx.append_basic_block(fun, if decided { "or_rhs" } else { "and_rhs" });
            let done = self.ctx.append_basic_block(fun, "logic_done");
            if decided {
                self.b.build_conditional_branch(a, done, more_bb).s()?;
            } else {
                self.b.build_conditional_branch(a, more_bb, done).s()?;
            }
            self.b.position_at_end(more_bb);
            let mark = (self.ir_len_ge.len(), self.ir_nonneg.len(), self.ir_small.len());
            if !decided {
                self.len_facts(f, cond_v, 0);
            }
            let b = self.ir_region(f, more, vals);
            self.ir_len_ge.truncate(mark.0);
            self.ir_nonneg.truncate(mark.1);
            self.ir_small.truncate(mark.2);
            let b = b?;
            let b = self.truth(b)?;
            let more_end = self.b.get_insert_block().unwrap();
            self.b.build_unconditional_branch(done).s()?;
            self.b.position_at_end(done);
            let phi = self.b.build_phi(self.ctx.bool_type(), "logic").s()?;
            phi.add_incoming(&[(&a, pre), (&b, more_end)]);
            return Ok(V::B(phi.as_basic_value().into_int_value()));
        }
        let bit = self.truth(cond)?;
        if matches!(ty, Ty::I64 | Ty::F64 | Ty::Bool) && self.spec_slow.is_none() && reads_elem(&f.body, cond_v, 0) && self.ir_spec_arms(then, els) {
            return self.ir_spec_if(f, ty, bit, then, els, vals);
        }
        let fun = self.cur_fn.ok_or("internal compiler error: `if` outside a function")?;
        let then_bb = self.ctx.append_basic_block(fun, "then");
        let else_bb = self.ctx.append_basic_block(fun, "else");
        let merge_bb = self.ctx.append_basic_block(fun, "merge");
        self.b.build_conditional_branch(bit, then_bb, else_bb).s()?;
        let mut incoming: Vec<(BasicValueEnum<'ctx>, inkwell::basic_block::BasicBlock<'ctx>)> = Vec::new();
        // (records kept in registers each branch gives: merged field by field)
        let mut recs: Vec<(RegRec<'ctx>, inkwell::basic_block::BasicBlock<'ctx>)> = Vec::new();
        // (each branch starts from the records in registers as they were
        // before it: one branch putting one back together for the old path
        // (its lists made held once again) must not hand the other its
        // values, which do not reach there; nor the code after the `if`)
        let before = self.reg_recs.clone();
        for (bb, region) in [(then_bb, then), (else_bb, els)] {
            self.b.position_at_end(bb);
            self.reg_recs.clone_from(&before);
            // (the lengths the condition tests, known in its `then`)
            let mark = (self.ir_len_ge.len(), self.ir_nonneg.len(), self.ir_small.len());
            if bb == then_bb {
                self.len_facts(f, cond_v, 0);
            }
            let v = self.ir_region(f, region, vals);
            self.ir_len_ge.truncate(mark.0);
            self.ir_nonneg.truncate(mark.1);
            self.ir_small.truncate(mark.2);
            let v = v?;
            if let Some(rr) = region.result.and_then(|x| self.reg_recs.get(&x.0)).cloned() {
                if !self.terminated() {
                    recs.push((rr, self.b.get_insert_block().unwrap()));
                    self.b.build_unconditional_branch(merge_bb).s()?;
                }
                continue;
            }
            if !self.terminated() {
                if ty != Ty::Unit {
                    // (a branch of what the function returns in its version
                    // giving parts: a tuple on the heap a call gave taken
                    // apart, as the other branches give theirs)
                    let v = if self.parts_mode && matches!(ty, Ty::Tup(_)) && matches!(v, V::P(..)) && tail_regions(f).contains(&(region as *const Region)) {
                        let es = mimic_check::types::tuple_elems(match ty {
                            Ty::Tup(t) => t,
                            _ => unreachable!(),
                        });
                        V::R(self.unpack_parts(v, &es)?, ty)
                    } else {
                        v
                    };
                    // (parts, a loop's state or a branch's changes: as they are)
                    let v = if matches!(v, V::R(_, t) if t == ty) { v } else { self.as_ty(v, ty, "branch value")? };
                    // a list: owned from either branch (one passed in is
                    // retained), so the if's list is owned
                    let v = if matches!(v, V::P(..)) { self.own(v)? } else { v };
                    incoming.push((self.basic(v), self.b.get_insert_block().unwrap()));
                }
                self.b.build_unconditional_branch(merge_bb).s()?;
            }
        }
        self.b.position_at_end(merge_bb);
        // (what the branches made is theirs; the records from before the
        // `if` as they were)
        self.reg_recs = before;
        if !recs.is_empty() {
            if !incoming.is_empty() {
                return Err("internal compiler error: an `if` giving a record in registers from one branch only".into());
            }
            let r = self.reg_merge(&recs)?;
            let shell = r.shell;
            self.reg_recs.insert(dst.0, r);
            return Ok(V::P(shell, true));
        }
        if ty == Ty::Unit {
            return Ok(self.null());
        }
        if incoming.is_empty() {
            self.b.build_unreachable().s()?;
            self.dead_block();
            return Ok(self.null());
        }
        // (a tuple in registers, a loop's or a branch's changes: a phi per
        // part, which LLVM follows part by part as it does not a struct's.
        // One a call gives as it is: a phi of the whole, so a call of the
        // function itself stays last and LLVM makes it a loop; split, the
        // call was followed by its parts taken apart, xxhash64's lanes
        // calling itself 262,144 deep)
        let from_call = |v: &BasicValueEnum<'ctx>| inkwell::values::BasicValue::as_instruction_value(v).is_some_and(|i| i.get_opcode() == inkwell::values::InstructionOpcode::Call);
        if let BasicValueEnum::StructValue(sv) = incoming[0].0
            && !incoming.iter().any(|(v, _)| from_call(v))
        {
            let st = sv.get_type();
            let mut out = st.get_undef();
            let mut phis = Vec::new();
            for k in 0..st.count_fields() {
                phis.push(self.b.build_phi(st.get_field_type_at_index(k).unwrap(), "if_part").s()?);
            }
            for (k, phi) in phis.iter().enumerate() {
                for (v, b) in &incoming {
                    let x = self.extract_at(v.into_struct_value(), k as u32, *b)?;
                    phi.add_incoming(&[(&x, *b)]);
                }
            }
            for (k, phi) in phis.iter().enumerate() {
                out = self.b.build_insert_value(out, phi.as_basic_value(), k as u32, "").s()?.into_struct_value();
            }
            // (parts: a struct of their own, not a tuple's representation)
            if self.flat(ty).is_none() && crate::fixed(ty).is_none() {
                return Ok(V::R(out, ty));
            }
            return Ok(self.val_of(out.into(), ty, false));
        }
        let phi = self.b.build_phi(incoming[0].0.get_type(), "if").s()?;
        for (v, b) in &incoming {
            phi.add_incoming(&[(v, *b)]);
        }
        // (parts a call gives, merged whole: a struct of their own)
        if let BasicValueEnum::StructValue(sv) = phi.as_basic_value()
            && self.flat(ty).is_none()
            && crate::fixed(ty).is_none()
        {
            return Ok(V::R(sv, ty));
        }
        // (a list, a record, a tuple, a map or a value of a type known only
        // when running, on the heap: owned from either
        // branch)
        let owned = matches!(ty, Ty::Arr(..) | Ty::Shaped(_) | Ty::Obj(_) | Ty::Tup(_) | Ty::Map(_) | Ty::Dyn) && matches!(self.val_of(phi.as_basic_value(), ty, false), V::P(..));
        Ok(self.val_of(phi.as_basic_value(), ty, owned))
    }

    /// What is known of a loop's numbers before its step runs: its index
    /// (0 up to the count less one), and each number of its state that a
    /// step only keeps or adds a number not negative to (`d += 1`), at
    /// least what it starts as (so `n % d` of a `d` from 2 up is a plain
    /// remainder, as on the old path, which knew it of the variable).
    #[allow(clippy::too_many_arguments)]
    fn loop_ranges(&mut self, ty: mimic_ir::Ty, init: mimic_ir::Val, var: mimic_ir::Val, count: Option<mimic_ir::Val>, index: Option<mimic_ir::Val>, done: Option<&Region>, step: &Region) {
        self.state_ranges(ty, init, var, done, step);
        // (a count of no known limit: none, else a bounds check is made
        // against an i64's limit)
        if let (Some(k), Some(c)) = (index, count)
            && let Some(&(_, hi)) = self.ir_ranges0.get(&c.0)
            && hi < i64::MAX
        {
            self.ir_ranges.insert(k.0, (0, hi.max(1) - 1));
            self.ir_ranges0.insert(k.0, (0, hi.max(1) - 1));
        }
        match ty {
            mimic_ir::Ty::I64 => {
                if let Some(&(lo, _)) = self.ir_ranges.get(&init.0)
                    && grows(step, step.result, var, None)
                {
                    self.ir_ranges.insert(var.0, (lo, i64::MAX));
                }
            }
            mimic_ir::Ty::Agg(_) => {
                let Some(starts) = self.ir_tuples.get(&init.0).cloned() else { return };
                let rs = starts.iter().enumerate().map(|(k, r)| r.filter(|_| grows_part(step, step.result, var, k as u32)).map(|(lo, _)| (lo, i64::MAX))).collect();
                self.ir_tuples.insert(var.0, rs);
            }
            _ => {}
        }
    }

    /// The ranges of a loop's state of numbers (the state itself, or each
    /// part of a tuple of them), from what it starts as and what its step
    /// can make, for the bounds checks and divisions reading it:
    /// - a counter: a part the step adds 1 to, the loop ending when it
    ///   equals a number made before the loop, starting at or below it
    ///   (`s => s.0 == n`): between its start and that number, and below the
    ///   number in the step; ending when it reaches it (`s.0 >= n`), the
    ///   step adding nothing negative: below it in the step;
    /// - a part the step makes in a range whatever the state is (`% m`):
    ///   that range and its start's.
    fn state_ranges(&mut self, ty: mimic_ir::Ty, init: mimic_ir::Val, var: mimic_ir::Val, done: Option<&Region>, step: &Region) {
        let parts: Vec<(Option<u32>, Option<crate::range::Range>)> = match ty {
            mimic_ir::Ty::I64 => vec![(None, self.ir_ranges0.get(&init.0).copied())],
            mimic_ir::Ty::Agg(_) => match self.ir_loops.tuples0.get(&init.0) {
                Some(rs) => rs.iter().enumerate().map(|(k, r)| (Some(k as u32), *r)).collect(),
                None => return,
            },
            _ => return,
        };
        let made = |k: Option<u32>| -> Option<mimic_ir::Val> {
            match k {
                None => step.result,
                Some(k) => match def_in(step, step.result?).map(|d| &d.op) {
                    Some(Op::Make(xs)) => xs.get(k as usize).copied(),
                    _ => None,
                },
            }
        };
        let n_parts = parts.len() as u32;
        for (k, start) in parts {
            let Some((lo, hi)) = start else { continue };
            let key = (var.0, k.unwrap_or(u32::MAX));
            if let Some(k) = k
                && lo >= 0
                && grows_part(step, step.result, var, k)
                && let Some(n) = done.and_then(|d| below_end(d, step, var, k, n_parts))
                && let Some(&l) = self.ir_loops.lens.get(&n.0)
            {
                self.ir_loops.below.insert(key, l);
            }
            let (mut whole, mut inner) = (None, None);
            if let Some((n, how)) = done.and_then(|d| counter_end(d, step, var, k)) {
                let nr = self.ir_ranges0.get(&n.0).copied();
                let grows_ok = match k {
                    None => grows(step, step.result, var, None),
                    Some(k) => grows_part(step, step.result, var, k),
                };
                match (how, nr) {
                    // (from at or below the end, one at a time: it meets it)
                    (Cmp::Eq, Some((nlo, nhi))) if hi <= nlo && made(k).is_some_and(|m| adds_one(step, m, var, k)) => {
                        whole = Some((lo, nhi));
                        inner = (nhi > lo).then(|| (lo, nhi - 1));
                    }
                    (Cmp::Ge, Some((_, nhi))) if grows_ok && nhi > lo => inner = Some((lo, nhi - 1)),
                    (Cmp::Gt, Some((_, nhi))) if grows_ok && nhi >= lo => inner = Some((lo, nhi)),
                    _ => {}
                }
            }
            if whole.is_none()
                && let Some(m) = made(k)
                && let Some((ml, mh)) = self.free_range(step, m, var)
            {
                whole = Some((lo.min(ml), hi.max(mh)));
            }
            if inner.is_none() {
                inner = whole;
            }
            match k {
                None => {
                    if let Some(r) = whole {
                        self.ir_ranges0.insert(var.0, r);
                        let r1 = match self.ir_ranges.get(&var.0) {
                            Some(&(a, b)) => (a.max(r.0), b.min(r.1)),
                            None => r,
                        };
                        self.ir_ranges.insert(var.0, r1);
                    }
                }
                Some(_) => {
                    if let Some(r) = whole {
                        self.ir_loops.parts.insert(key, r);
                    }
                }
            }
            if let Some(r) = inner {
                self.ir_loops.in_step.insert(key, r);
            }
        }
    }

    /// The step of the loop over `var` starts: what is known of the state
    /// there (state_ranges).
    fn step_ranges(&mut self, var: mimic_ir::Val) {
        let mine: Vec<((u32, u32), crate::range::Range)> = self.ir_loops.in_step.iter().filter(|(k, _)| k.0 == var.0).map(|(k, r)| (*k, *r)).collect();
        for (key, r) in mine {
            self.ir_loops.in_step.remove(&key);
            if key.1 == u32::MAX {
                self.ir_ranges0.insert(var.0, r);
                let r1 = match self.ir_ranges.get(&var.0) {
                    Some(&(a, b)) => (a.max(r.0), b.min(r.1)),
                    None => r,
                };
                self.ir_ranges.insert(var.0, r1);
            } else {
                self.ir_loops.parts.insert(key, r);
            }
        }
    }

    /// The range of `v`, made in the step `r` of the loop over `var`,
    /// whatever the state is: from numbers, values made before the loop,
    /// elements of lists whose numbers are known and operators on them.
    fn free_range(&self, r: &Region, v: mimic_ir::Val, var: mimic_ir::Val) -> Option<crate::range::Range> {
        if v == var {
            return None;
        }
        let Some(d) = def_in(r, v) else { return self.ir_ranges0.get(&v.0).copied() };
        match &d.op {
            Op::Int(n) => Some((*n, *n)),
            Op::Bin(op, a, b) => crate::range::binary(*op, self.free_range(r, *a, var), self.free_range(r, *b, var)),
            Op::Index(l, _, El::I64, _) if def_in(r, *l).is_none() => self.ir_elems.get(&l.0).copied(),
            Op::If { then, els, .. } => {
                let (a, b) = (self.free_range(r, then.result?, var)?, self.free_range(r, els.result?, var)?);
                Some((a.0.min(b.0), a.1.max(b.1)))
            }
            _ => None,
        }
    }

    /// A loop over `done` and `step` starts here: an index of a list made
    /// before it, whose range is known, is checked in the block before it
    /// (loop_check).
    pub(crate) fn loop_open(&mut self, var: mimic_ir::Val, index: Option<mimic_ir::Val>, count: Option<mimic_ir::Val>, done: Option<&Region>, step: &Region) -> R<()> {
        // (every value made inside, the states and indices of loops inside
        // it among them)
        fn defs(r: &Region, out: &mut std::collections::HashSet<u32>) {
            for i in &r.insts {
                out.insert(i.dst.0);
                if let Op::Loop { var, index, .. } = &i.op {
                    out.insert(var.0);
                    out.extend(index.map(|x| x.0));
                }
                for g in i.op.regions() {
                    defs(g, out);
                }
            }
        }
        let mut inside: std::collections::HashSet<u32> = std::iter::once(var.0).chain(index.map(|x| x.0)).collect();
        if let Some(d) = done {
            defs(d, &mut inside);
        }
        defs(step, &mut inside);
        let always: std::collections::HashSet<u32> = done.iter().flat_map(|d| d.insts.iter()).chain(step.insts.iter()).map(|i| i.dst.0).collect();
        fn grows(r: &Region) -> bool {
            r.insts.iter().any(|i| {
                matches!(&i.op, Op::Push { .. } | Op::Concat { .. } | Op::Join(_))
                    || matches!(&i.op, Op::With { changes, .. } if changes.iter().any(|(_, cs)| cs.iter().any(|c| !matches!(c, mimic_ir::Change::Put(..)))))
                    || i.op.regions().into_iter().any(grows)
            })
        }
        let grows = done.is_some_and(grows) || grows(step);
        let f = self.cur_fn.ok_or("internal compiler error: a loop outside a function")?;
        let pre = self.ctx.append_basic_block(f, "loop_pre");
        self.b.build_unconditional_branch(pre).s()?;
        self.b.position_at_end(pre);
        // (the index, and the index plus a number made before the loop,
        // as a `for` over `lo ‥ hi` makes its variable first in its step)
        let counted = match (index, count) {
            (Some(k), Some(c)) => {
                let mut ivs = vec![(k, None)];
                for i in &step.insts {
                    if let Op::Bin(mimic_syntax::ast::BinOp::Add, a, b) = &i.op
                        && i.ty == mimic_ir::Ty::I64
                    {
                        let lo = if *b == k { *a } else if *a == k { *b } else { continue };
                        if !inside.contains(&lo.0) {
                            ivs.push((i.dst, Some(lo)));
                        }
                    }
                }
                Some((c, ivs))
            }
            _ => None,
        };
        self.ir_loops.open.push(OpenLoop { pre, inside, checks: std::collections::HashMap::new(), counted, count_checks: std::collections::HashMap::new(), reg: Vec::new(), hdrs: std::collections::HashMap::new(), always, arrays: false, grows });
        Ok(())
    }

    pub(crate) fn loop_close(&mut self) {
        // (the lists only this loop held: forgotten with it, as IR values
        // are numbered afresh in each function)
        if let Some(l) = self.ir_loops.open.pop() {
            for (chain, ..) in &l.reg {
                self.ir_loops.held.retain(|v| !chain.contains(v));
            }
        }
    }

    /// `xs[i]`, `xs` (the IR value `list`, at `p`) made before the loop
    /// being compiled and `i` at most `hi`: `hi < ≢ xs` and the list's
    /// kind checked once, in the block before the loop (where the list is
    /// already made); that check's result. None: not such an index.
    /// The kind word and length of `list` (at `p`), made before the
    /// innermost open loop and not kept in registers: loaded once, in the
    /// block before the loop (a list made before a loop never changes in
    /// it: a change in place would be of a value made inside). None
    /// outside a loop, and for a read `at` (the value it makes) on a
    /// branch of the step, unless a read made at every step loaded the
    /// header already: kept in registers through the whole loop for a
    /// read made on some steps only, it made the other branches spill
    /// (sieve's crossing off, +6–20% on x86). Nor in a loop whose state
    /// keeps a list in registers as an array: LLVM copied such a loop on a
    /// condition it made up from `i < n` (n read before it), and in the
    /// copy vm's stack of 16 numbers was stored whole to memory at each
    /// read (+60–150%); turning that LLVM step off for every loop made
    /// segments' search 13% slower.
    fn loop_hdr(&mut self, list: mimic_ir::Val, p: PointerValue<'ctx>, at: mimic_ir::Val) -> R<Option<(IntValue<'ctx>, IntValue<'ctx>)>> {
        let Some(top) = self.ir_loops.open.last() else { return Ok(None) };
        if top.inside.contains(&list.0) || self.reg_lists.contains_key(&list.0) || self.ir_loops.held.contains(&list.0) || top.arrays {
            return Ok(None);
        }
        if let Some(&h) = top.hdrs.get(&list.0) {
            return Ok(Some(h));
        }
        if !top.always.contains(&at.0) {
            return Ok(None);
        }
        let pre = top.pre;
        let here = self.b.get_insert_block().ok_or("internal compiler error: no block")?;
        match pre.get_terminator() {
            Some(t) => self.b.position_before(&t),
            None => self.b.position_at_end(pre),
        }
        let i64t = self.ctx.i64_type();
        let vt = self.val_ty();
        let kind = self.b.build_load(i64t, self.b.build_struct_gep(vt, p, 1, "").s()?, "kind").s()?;
        self.tbaa(kind, "header")?;
        let len = self.b.build_load(i64t, self.b.build_struct_gep(vt, p, 3, "").s()?, "len").s()?;
        self.tbaa(len, "header")?;
        self.b.position_at_end(here);
        let h = (kind.into_int_value(), len.into_int_value());
        if let Some(top) = self.ir_loops.open.last_mut() {
            top.hdrs.insert(list.0, h);
        }
        Ok(Some(h))
    }

    fn loop_check(&mut self, list: mimic_ir::Val, p: PointerValue<'ctx>, hi: i64, el: El) -> R<Option<IntValue<'ctx>>> {
        let Some(top) = self.ir_loops.open.last() else { return Ok(None) };
        if top.inside.contains(&list.0) || self.reg_lists.contains_key(&list.0) || matches!(el, El::Obj(_) | El::Str | El::Rows(_)) {
            return Ok(None);
        }
        let want = self.kind_want(el);
        if let Some(&(h, ok)) = top.checks.get(&(list.0, want))
            && h >= hi
        {
            return Ok(Some(ok));
        }
        let pre = top.pre;
        let here = self.b.get_insert_block().ok_or("internal compiler error: no block")?;
        match pre.get_terminator() {
            Some(t) => self.b.position_before(&t),
            None => self.b.position_at_end(pre),
        }
        let i64t = self.ctx.i64_type();
        let vt = self.val_ty();
        let kind = self.b.build_load(i64t, self.b.build_struct_gep(vt, p, 1, "").s()?, "kind").s()?;
        self.tbaa(kind, "header")?;
        let len = self.b.build_load(i64t, self.b.build_struct_gep(vt, p, 3, "").s()?, "len").s()?;
        self.tbaa(len, "header")?;
        let ok_k = self.kind_is(kind.into_int_value(), el)?;
        let ok_h = self.b.build_int_compare(inkwell::IntPredicate::ULT, i64t.const_int(hi as u64, false), len.into_int_value(), "").s()?;
        let ok = self.b.build_and(ok_k, ok_h, "pre_ok").s()?;
        self.b.position_at_end(here);
        if let Some(top) = self.ir_loops.open.last_mut() {
            top.checks.insert((list.0, want), (hi, ok));
        }
        Ok(Some(ok))
    }

    /// The open counted loop whose index `k` is (or its index plus a
    /// number made before it), innermost first: its place in the stack,
    /// its count and that number.
    fn counted_of(&self, k: mimic_ir::Val) -> Option<(usize, mimic_ir::Val, Option<mimic_ir::Val>)> {
        self.ir_loops.open.iter().enumerate().rev().find_map(|(at, l)| {
            let (c, ivs) = l.counted.as_ref()?;
            ivs.iter().find(|(v, _)| *v == k).map(|(_, lo)| (at, *c, *lo))
        })
    }

    /// `lo >= 0 and lo + count <= len`, made at the end of block `b`
    /// (before its terminator), `count` and `lo` (absent: 0) values made
    /// before the loop: every index `lo + i` of its steps below `len`.
    /// (`lo + count` is `max(hi, lo)` for a range, so does not overflow;
    /// a count below zero stops the program before the first step.)
    fn count_fits(&mut self, b: inkwell::basic_block::BasicBlock<'ctx>, count: mimic_ir::Val, lo: Option<mimic_ir::Val>, len: impl FnOnce(&mut Self) -> R<IntValue<'ctx>>, vals: &[Option<V<'ctx>>]) -> R<IntValue<'ctx>> {
        let here = self.b.get_insert_block().ok_or("internal compiler error: no block")?;
        match b.get_terminator() {
            Some(t) => self.b.position_before(&t),
            None => self.b.position_at_end(b),
        }
        let get = |v: mimic_ir::Val| vals[v.0 as usize].ok_or_else(|| format!("internal compiler error: IR value {v} has no LLVM value"));
        let i64t = self.ctx.i64_type();
        let n = self.to_i64(get(count)?)?;
        let len = len(self)?;
        let ok = match lo {
            Some(lo) => {
                let lo = self.to_i64(get(lo)?)?;
                let top = self.b.build_int_add(lo, n, "").s()?;
                let pos = self.b.build_int_compare(inkwell::IntPredicate::SGE, lo, i64t.const_zero(), "").s()?;
                let fits = self.b.build_int_compare(inkwell::IntPredicate::ULE, top, len, "").s()?;
                self.b.build_and(pos, fits, "").s()?
            }
            None => self.b.build_int_compare(inkwell::IntPredicate::ULE, n, len, "").s()?,
        };
        self.b.position_at_end(here);
        Ok(ok)
    }

    /// `xs[k]`, `xs` (the IR value `list`, at `p`) made before the counted
    /// loop whose index `k` is (see counted_of): the list's kind and its
    /// length against the loop's count checked once, in the block before
    /// the loop; that check's result. None: not such an index.
    fn count_check(&mut self, list: mimic_ir::Val, p: PointerValue<'ctx>, k: mimic_ir::Val, el: El, vals: &[Option<V<'ctx>>]) -> R<Option<IntValue<'ctx>>> {
        if self.reg_lists.contains_key(&list.0) || matches!(el, El::Obj(_) | El::Str | El::Rows(_)) {
            return Ok(None);
        }
        let Some((at, count, lo)) = self.counted_of(k) else { return Ok(None) };
        let l = &self.ir_loops.open[at];
        if l.inside.contains(&list.0) {
            return Ok(None);
        }
        let want = self.kind_want(el);
        if let Some(&ok) = l.count_checks.get(&(list.0, want, k.0)) {
            return Ok(Some(ok));
        }
        let pre = l.pre;
        let len_kind = std::cell::Cell::new(None);
        let ok = self.count_fits(
            pre,
            count,
            lo,
            |cg| {
                let i64t = cg.ctx.i64_type();
                let vt = cg.val_ty();
                let kind = cg.b.build_load(i64t, cg.b.build_struct_gep(vt, p, 1, "").s()?, "kind").s()?;
                cg.tbaa(kind, "header")?;
                let len = cg.b.build_load(i64t, cg.b.build_struct_gep(vt, p, 3, "").s()?, "len").s()?;
                cg.tbaa(len, "header")?;
                let ok_k = cg.kind_is(kind.into_int_value(), el)?;
                len_kind.set(Some(ok_k));
                Ok(len.into_int_value())
            },
            vals,
        )?;
        let ok_k = len_kind.get().ok_or("internal compiler error: a list's kind not checked")?;
        let here = self.b.get_insert_block().ok_or("internal compiler error: no block")?;
        match pre.get_terminator() {
            Some(t) => self.b.position_before(&t),
            None => self.b.position_at_end(pre),
        }
        let ok = self.b.build_and(ok_k, ok, "count_ok").s()?;
        self.b.position_at_end(here);
        self.ir_loops.open[at].count_checks.insert((list.0, want, k.0), ok);
        Ok(Some(ok))
    }

    /// `xs[k]` read or `xs[k] = v`, `xs` a list kept in registers by the
    /// counted loop whose index `k` is (the loop's own list, or a change
    /// of it in its step): its length when the loop starts against the
    /// loop's count, checked once, after it is read (the step can only
    /// make the list longer). None: not such an index.
    fn reg_count_check(&mut self, list: mimic_ir::Val, k: mimic_ir::Val, vals: &[Option<V<'ctx>>]) -> R<Option<IntValue<'ctx>>> {
        let Some((at, count, lo)) = self.counted_of(k) else { return Ok(None) };
        let Some(j) = self.ir_loops.open[at].reg.iter().position(|(chain, ..)| chain.contains(&list.0)) else { return Ok(None) };
        let (_, len0, b) = self.ir_loops.open[at].reg[j];
        // (one per list and index: `u32::MAX - j` for the list, `u64::MAX`
        // for the kind, such a list being of its own kind)
        let key = (u32::MAX - j as u32, u64::MAX, k.0);
        if let Some(&ok) = self.ir_loops.open[at].count_checks.get(&key) {
            return Ok(Some(ok));
        }
        let ok = self.count_fits(b, count, lo, |_| Ok(len0), vals)?;
        self.ir_loops.open[at].count_checks.insert(key, ok);
        Ok(Some(ok))
    }

    /// Part `k` of the struct `v`, read at the end of block `b` (before its
    /// terminator), where `v` is known.
    fn extract_at(&mut self, v: inkwell::values::StructValue<'ctx>, k: u32, b: inkwell::basic_block::BasicBlock<'ctx>) -> R<BasicValueEnum<'ctx>> {
        let here = self.b.get_insert_block().unwrap();
        match b.get_terminator() {
            Some(t) => self.b.position_before(&t),
            None => self.b.position_at_end(b),
        }
        let x = self.b.build_extract_value(v, k, "").s()?;
        self.b.position_at_end(here);
        Ok(x)
    }
}

/// The instruction defining `v`: in the function's body or the region
/// being compiled.
fn def_of<'f>(f: &'f Function, r: &'f Region, v: mimic_ir::Val) -> Option<&'f Op> {
    r.insts.iter().chain(&f.body.insts).find(|i| i.dst == v).map(|i| &i.op)
}

/// `(x << r | x >>> (32 - r)) & 0xFFFFFFFF` (either order of `|` and of
/// `&`): its `x` and `r`.
fn rotate32(f: &Function, r: &Region, a: mimic_ir::Val, b: mimic_ir::Val) -> Option<(mimic_ir::Val, mimic_ir::Val)> {
    use mimic_syntax::ast::BinOp::*;
    let int = |v| matches!(def_of(f, r, v), Some(Op::Int(n)) if *n == 0xFFFF_FFFF);
    let or = if int(b) { a } else if int(a) { b } else { return None };
    let Some(Op::Bin(BitOr, p, q)) = def_of(f, r, or) else { return None };
    let parts = |s, u| -> Option<(mimic_ir::Val, mimic_ir::Val)> {
        let Some(Op::Bin(Shl, x, rr)) = def_of(f, r, s) else { return None };
        let Some(Op::Bin(UShr, x2, t)) = def_of(f, r, u) else { return None };
        let Some(Op::Bin(Sub, c, rr2)) = def_of(f, r, *t) else { return None };
        (x == x2 && rr == rr2 && matches!(def_of(f, r, *c), Some(Op::Int(32)))).then_some((*x, *rr))
    };
    parts(*p, *q).or_else(|| parts(*q, *p))
}

/// The IR type of a list of bytes.
fn bytes_ty() -> mimic_ir::Ty {
    mimic_ir::Ty::List(Ty::Arr(El::U8, 0))
}

fn f64_list_ty() -> mimic_ir::Ty {
    mimic_ir::Ty::List(Ty::Arr(El::F64, 0))
}

impl<'ctx> Cg<'ctx, '_> {
    /// The parameters (count, list) of a function counting down to 0 that
    /// pushes one element onto its list at each step and gives the list at
    /// the end: `if n == 0 { acc } else { … f(n - 1, …, push(acc, …)) }`, the
    /// list one of numbers. Its result has `n` more elements than the list
    /// it is handed, exactly.
    fn countdown_push(&self) -> Option<(usize, usize)> {
        use mimic_check::{FnKind, Resolved};
        use mimic_syntax::ast::{BinOp, Expr, ExprKind};
        let fid = self.cur_fid?;
        let FnKind::User(d) = &self.p.fns[fid].kind else { return None };
        let tail = d.body.tail.as_deref()?;
        if !d.body.stmts.is_empty() {
            return None;
        }
        let ExprKind::If { cond, then, els: Some(els) } = &tail.kind else { return None };
        let name_of = |e: &Expr| match &e.kind {
            ExprKind::Path(p) if p.len() == 1 => Some(p[0].clone()),
            _ => None,
        };
        let param = |n: &str| d.params.iter().position(|q| q.name == n);
        // n == 0 (or 0 == n, n <= 0)
        let ExprKind::Binary { op, lhs, rhs } = &cond.kind else { return None };
        let count = match (op, &lhs.kind, &rhs.kind) {
            (BinOp::Eq | BinOp::Le, _, ExprKind::Int(0)) => name_of(lhs)?,
            (BinOp::Eq, ExprKind::Int(0), _) => name_of(rhs)?,
            _ => return None,
        };
        let ci = param(&count)?;
        // then: the list itself
        let acc = name_of(then.tail.as_deref()?)?;
        if !then.stmts.is_empty() {
            return None;
        }
        let ai = param(&acc)?;
        // else: a block ending in the call of itself
        let ExprKind::Block(eb) = &els.kind else { return None };
        let ExprKind::Call { callee, args } = &eb.tail.as_deref()?.kind else { return None };
        let ExprKind::Path(cp) = &callee.kind else { return None };
        if !matches!(self.p.lookup(self.cur_mod, cp), Some(Resolved::Fn(g)) if g == fid) || args.len() != d.params.len() {
            return None;
        }
        // its count n - 1
        let ExprKind::Binary { op: BinOp::Sub, lhs: cl, rhs: cr } = &args[ci].kind else { return None };
        if name_of(cl).as_deref() != Some(count.as_str()) || !matches!(cr.kind, ExprKind::Int(1)) {
            return None;
        }
        // its list push(acc, …), the prelude's push
        let ExprKind::Call { callee: pc, args: pa } = &args[ai].kind else { return None };
        let ExprKind::Path(pp) = &pc.kind else { return None };
        let Some(Resolved::Fn(pf)) = self.p.lookup(self.cur_mod, pp) else { return None };
        let m = &self.p.mods[self.p.fns[pf].module];
        if self.p.fns[pf].name != "push" || m.name != "prelude" || m.package != "std" || pa.len() != 2 || name_of(&pa[0]).as_deref() != Some(acc.as_str()) {
            return None;
        }
        Some((ci, ai))
    }

    /// The list parameter `n` taken over at the start of a countdown that
    /// pushes once a step (countdown_push): room for its whole result made
    /// once (mim_reserve_own), not doubled step by step; checked inline at
    /// each step after the first (room recorded, enough). Anything else: p.
    pub(crate) fn countdown_reserve(&mut self, n: usize, p: PointerValue<'ctx>) -> R<PointerValue<'ctx>> {
        use inkwell::IntPredicate;
        use mimic_check::FnKind;
        let Some((ci, ai)) = self.countdown_push() else { return Ok(p) };
        if ai != n || !self.heap_ok() {
            return Ok(p);
        }
        let Some(fid) = self.cur_fid else { return Ok(p) };
        let FnKind::User(d) = &self.p.fns[fid].kind else { return Ok(p) };
        let cname = d.params[ci].name.clone();
        let aname = d.params[ai].name.clone();
        // (lists of 8-byte numbers: the room counted in those)
        if !self.scopes[0].iter().any(|l| l.name == aname && matches!(l.ty, Ty::Arr(El::I64 | El::F64, _))) {
            return Ok(p);
        }
        let Some(l) = self.scopes[0].iter().find(|l| l.name == cname) else { return Ok(p) };
        if l.ty != Ty::I64 {
            return Ok(p);
        }
        let Some(f) = self.cur_fn else { return Ok(p) };
        let i64t = self.ctx.i64_type();
        let extra = self.b.build_load(i64t, l.slot, "count").s()?.into_int_value();
        // (skipped once the list has room recorded: reserved by an earlier
        // step, or grown past the pools already; and for a count the pools
        // hold, 32 numbers or fewer. Two tests a step: the full check, with
        // the length, cost 7% of movingavg's instructions)
        let desc = self.b.build_load(self.ptr, self.b.build_struct_gep(self.val_ty(), p, 4, "").s()?, "desc").s()?.into_pointer_value();
        let recorded = self.b.build_is_not_null(desc, "recorded").s()?;
        let few = self.b.build_int_compare(IntPredicate::SLE, extra, i64t.const_int(32, false), "").s()?;
        let skip = self.b.build_or(recorded, few, "").s()?;
        let here = self.b.get_insert_block().unwrap();
        let (go, done) = (self.ctx.append_basic_block(f, "reserve"), self.ctx.append_basic_block(f, "reserved"));
        self.b.build_conditional_branch(skip, done, go).s()?;
        self.b.position_at_end(go);
        let r = self.call_rt_ptr("mim_reserve_own", &[p.into(), extra.into()])?;
        let r = self.basic(r).into_pointer_value();
        let go_end = self.b.get_insert_block().unwrap();
        self.b.build_unconditional_branch(done).s()?;
        self.b.position_at_end(done);
        let phi = self.b.build_phi(self.ptr, "acc").s()?;
        phi.add_incoming(&[(&p, here), (&r, go_end)]);
        Ok(phi.as_basic_value().into_pointer_value())
    }
}

/// The instruction defining `v` anywhere in `r` (its regions included).
/// Whether value `v` of a condition is made from a list's element (read
/// directly, or through arithmetic on one): data a branch on it may not
/// guess (`x == b[j - 1]`), unlike indices, lengths and values the same at
/// every step (`c >= w`), which it guesses right. Only then are both arms
/// of an `if` made ahead of its choice (ir_spec_if).
fn reads_elem(body: &Region, v: mimic_ir::Val, depth: u32) -> bool {
    if depth > 8 {
        return false;
    }
    match def_in(body, v).map(|i| &i.op) {
        Some(Op::Index(..) | Op::GetAt(..)) => true,
        Some(Op::Bin(_, a, b)) => reads_elem(body, *a, depth + 1) || reads_elem(body, *b, depth + 1),
        Some(Op::Un(_, a)) => reads_elem(body, *a, depth + 1),
        _ => false,
    }
}

impl<'ctx> Cg<'ctx, '_> {
    /// The lengths a truth value `c` tests (`≢ d >= 20`, `≢ d > n`, both
    /// sides of an `and`, an `and` made as an `if`): each a list and a
    /// length it is known to have at least where `c` holds.
    fn len_facts(&mut self, f: &Function, c: mimic_ir::Val, depth: u32) {
        if depth > 8 {
            return;
        }
        let Some(d) = def_in(&f.body, c) else { return };
        match &d.op {
            Op::Bin(op @ (mimic_syntax::ast::BinOp::Ge | mimic_syntax::ast::BinOp::Gt | mimic_syntax::ast::BinOp::Eq), a, b) => {
                let (a, b, gt) = (*a, *b, *op == mimic_syntax::ast::BinOp::Gt);
                let Some(Op::Len(l)) = def_in(&f.body, a).map(|i| i.op.clone()) else {
                    // `x >= 0`: x not negative
                    if !gt && *op == mimic_syntax::ast::BinOp::Ge && self.ir_ranges0.get(&b.0).is_some_and(|r| r.0 >= 0) {
                        self.ir_nonneg.push(a.0);
                    }
                    // `≢ d - at >= n` (`at` not negative): n at most a length
                    if *op != mimic_syntax::ast::BinOp::Eq
                        && let Some(Op::Bin(mimic_syntax::ast::BinOp::Sub, l, at)) = def_in(&f.body, a).map(|i| &i.op)
                        && matches!(def_in(&f.body, *l).map(|i| &i.op), Some(Op::Len(_)))
                        && self.nonneg(f, *at, 0)
                    {
                        self.ir_small.push(b.0);
                    }
                    return;
                };
                let more = i64::from(gt);
                // `≢ d >= 20`: a length known when compiling
                if let Some(&(lo, _)) = self.ir_ranges0.get(&b.0)
                    && lo.saturating_add(more) > 0
                {
                    self.ir_len_ge.push((l.0, None, lo.saturating_add(more)));
                }
                // `≢ d >= at + 20`: past a place known only when running
                if let Some((s, c)) = self.plus_const(f, b) {
                    self.ir_len_ge.push((l.0, Some(s.0), c.saturating_add(more)));
                }
            }
            Op::Bin(mimic_syntax::ast::BinOp::And, a, b) => {
                let (a, b) = (*a, *b);
                self.len_facts(f, a, depth + 1);
                self.len_facts(f, b, depth + 1);
            }
            Op::If { cond, then, els } if const_bool(els) == Some(false) => {
                let (c0, r) = (*cond, then.result);
                self.len_facts(f, c0, depth + 1);
                if let Some(r) = r {
                    self.len_facts(f, r, depth + 1);
                }
            }
            _ => {}
        }
    }
}

impl<'ctx> Cg<'ctx, '_> {
    /// `v` as `s + c`, `c` a number known when compiling.
    fn plus_const(&self, f: &Function, v: mimic_ir::Val) -> Option<(mimic_ir::Val, i64)> {
        let Op::Bin(mimic_syntax::ast::BinOp::Add, a, b) = def_in(&f.body, v)?.op else { return None };
        let k = |x: mimic_ir::Val| self.ir_ranges0.get(&x.0).filter(|r| r.0 == r.1).map(|r| r.0);
        match (k(a), k(b)) {
            (_, Some(c)) => Some((a, c)),
            (Some(c), _) => Some((b, c)),
            _ => None,
        }
    }

    /// `v`, an `|` of bytes of one list shifted into place (`(d[at] << 24)
    /// | (d[at + 1] << 16) | (d[at + 2] << 8) | d[at + 3]`), each read
    /// proven inside the list: those bytes loaded at once and swapped into
    /// a number (the byte reads, then unused, are dropped by LLVM).
    fn be_read(&self, f: &Function, v: mimic_ir::Val, vals: &[Option<V<'ctx>>]) -> R<Option<V<'ctx>>> {
        use mimic_syntax::ast::BinOp;
        // the leaves: (list, index, shift)
        fn leaves(cg: &Cg<'_, '_>, f: &Function, v: mimic_ir::Val, out: &mut Vec<(mimic_ir::Val, mimic_ir::Val, i64)>, depth: u32) -> bool {
            if depth > 8 || out.len() > 8 {
                return false;
            }
            match def_in(&f.body, v).map(|i| &i.op) {
                Some(Op::Bin(BinOp::BitOr, a, b)) => leaves(cg, f, *a, out, depth + 1) && leaves(cg, f, *b, out, depth + 1),
                Some(Op::Bin(BinOp::Shl, x, s)) => {
                    let Some(&(k, k2)) = cg.ir_ranges0.get(&s.0) else { return false };
                    match def_in(&f.body, *x).map(|i| &i.op) {
                        Some(Op::Index(l, i, El::U8, _)) if k == k2 => {
                            out.push((*l, *i, k));
                            true
                        }
                        _ => false,
                    }
                }
                Some(Op::Index(l, i, El::U8, _)) => {
                    out.push((*l, *i, 0));
                    true
                }
                _ => false,
            }
        }
        let mut ls = Vec::new();
        if !leaves(self, f, v, &mut ls, 0) || !matches!(ls.len(), 2 | 4 | 8) {
            return Ok(None);
        }
        let l = ls[0].0;
        if ls.iter().any(|x| x.0 != l) || !self.ir_kinded.contains(&l.0) {
            return Ok(None);
        }
        // each index: the same base plus 0 … n - 1, shifted 8 × (n - 1 - j)
        let n = ls.len() as i64;
        let place = |k: mimic_ir::Val| -> Option<(Option<u32>, i64)> {
            match self.ir_ranges0.get(&k.0) {
                Some(&(a, b)) if a == b => Some((None, a)),
                _ => self.plus_const(f, k).map(|(s, c)| (Some(s.0), c)),
            }
        };
        let mut at: Vec<(Option<u32>, i64, i64, mimic_ir::Val)> = Vec::new();
        for &(_, k, sh) in &ls {
            let Some((s, c)) = place(k) else { return Ok(None) };
            at.push((s, c, sh, k));
        }
        at.sort_by_key(|x| x.1);
        let (sym, d0) = (at[0].0, at[0].1);
        for (j, x) in at.iter().enumerate() {
            if x.0 != sym || x.1 != d0 + j as i64 || x.2 != 8 * (n - 1 - j as i64) {
                return Ok(None);
            }
        }
        if ls.iter().any(|&(l, k, _)| !self.index_below_len(f, l, k)) {
            return Ok(None);
        }
        let Some(V::P(p, _)) = vals.get(l.0 as usize).copied().flatten() else { return Ok(None) };
        let Some(first) = vals.get(at[0].3.0 as usize).copied().flatten() else { return Ok(None) };
        let ix = self.to_i64(first)?;
        let i32t = self.ctx.i32_type();
        let data = unsafe { self.b.build_in_bounds_gep(self.val_ty(), p, &[i32t.const_int(1, false)], "data").s()? };
        let addr = unsafe { self.b.build_in_bounds_gep(self.ctx.i8_type(), data, &[ix], "").s()? };
        let it = match n {
            2 => self.ctx.i16_type(),
            4 => self.ctx.i32_type(),
            _ => self.ctx.i64_type(),
        };
        let w = self.b.build_load(it, addr, "be").s()?;
        if let Some(inst) = inkwell::values::BasicValue::as_instruction_value(&w) {
            inst.set_alignment(1).map_err(|e| e.to_string())?;
        }
        let bswap = inkwell::intrinsics::Intrinsic::find("llvm.bswap").ok_or("missing LLVM intrinsic llvm.bswap")?;
        let fun = bswap.get_declaration(&self.module, &[it.into()]).ok_or("cannot declare llvm.bswap")?;
        let x = self.b.build_call(fun, &[w.into()], "").s()?.try_as_basic_value().basic().unwrap().into_int_value();
        let x = if n == 8 { x } else { self.b.build_int_z_extend(x, self.ctx.i64_type(), "").s()? };
        Ok(Some(V::I(x)))
    }

    /// Whether `v` is never negative here: by its range, a test on the
    /// path (`n >= 0`), or as a sum of such that cannot wrap.
    fn nonneg(&self, f: &Function, v: mimic_ir::Val, depth: u32) -> bool {
        if self.ir_ranges0.get(&v.0).is_some_and(|r| r.0 >= 0) || self.ir_nonneg.contains(&v.0) {
            return true;
        }
        if depth > 6 {
            return false;
        }
        match def_in(&f.body, v).map(|i| &i.op) {
            Some(Op::Bin(mimic_syntax::ast::BinOp::Add, a, b)) => {
                self.nonneg(f, *a, depth + 1) && self.nonneg(f, *b, depth + 1) && self.upper(f, *a, depth + 1).zip(self.upper(f, *b, depth + 1)).is_some_and(|(x, y)| x.checked_add(y).is_some())
            }
            _ => false,
        }
    }

    /// The most `v` can be here, when known: by its range, its type (a
    /// `u16`), as a length or at most one (`≢ d - at >= n`), or as a sum of
    /// such. (A list holds fewer than 2^48 elements: no machine addresses
    /// more.)
    fn upper(&self, f: &Function, v: mimic_ir::Val, depth: u32) -> Option<i64> {
        const LEN_MAX: i64 = 1 << 48;
        if let Some(&(_, hi)) = self.ir_ranges0.get(&v.0) {
            return Some(hi);
        }
        if self.ir_small.contains(&v.0) {
            return Some(LEN_MAX);
        }
        if depth > 6 {
            return None;
        }
        let i = def_in(&f.body, v)?;
        match &i.op {
            Op::Len(_) => Some(LEN_MAX),
            Op::Bin(mimic_syntax::ast::BinOp::Add, a, b) => self.upper(f, *a, depth + 1)?.checked_add(self.upper(f, *b, depth + 1)?),
            _ => match i.ty {
                mimic_ir::Ty::Int(k) if k.signed() => Some((1i64 << (k.width() - 1)) - 1),
                mimic_ir::Ty::Int(k) if k.width() < 64 => Some((1i64 << k.width()) - 1),
                _ => None,
            },
        }
    }

    /// Whether index `k` of list `l` is below a length the path has tested
    /// (and not negative): `d[3]` where `≢ d >= 20`, `d[at + 3]` where
    /// `≢ d >= at + 20` and `at` is not negative nor so large `at + 20`
    /// wraps.
    fn index_below_len(&self, f: &Function, l: mimic_ir::Val, k: mimic_ir::Val) -> bool {
        let facts: Vec<(Option<u32>, i64)> = self.ir_len_ge.iter().filter(|x| x.0 == l.0).map(|x| (x.1, x.2)).collect();
        if facts.is_empty() {
            return false;
        }
        if let Some(&(lo, hi)) = self.ir_ranges0.get(&k.0)
            && lo >= 0
            && facts.iter().any(|&(s, n)| s.is_none() && hi < n)
        {
            return true;
        }
        let Some((s, d)) = self.plus_const(f, k) else { return false };
        // (and `at + 20` cannot wrap past the largest number, which would
        // make the test pass whatever the length)
        d >= 0 && self.nonneg(f, s, 0) && self.upper(f, s, 0).is_some_and(|hi| facts.iter().any(|&(fs, n)| fs == Some(s.0) && d < n && hi.checked_add(n).is_some()))
    }
}

fn def_in(r: &Region, v: mimic_ir::Val) -> Option<&mimic_ir::Inst> {
    for i in &r.insts {
        if i.dst == v {
            return Some(i);
        }
        for g in i.op.regions() {
            if let Some(d) = def_in(g, v) {
                return Some(d);
            }
        }
    }
    None
}

/// Whether the number `v` (of a loop's step `r`) is the loop's state
/// `var`'s part `k` (`var` itself when `k` is none) with only numbers not
/// negative added to it, in every branch.
fn grows(r: &Region, v: Option<mimic_ir::Val>, var: mimic_ir::Val, k: Option<u32>) -> bool {
    let Some(v) = v else { return false };
    if k.is_none() && v == var {
        return true;
    }
    let nonneg = |x: mimic_ir::Val| matches!(def_in(r, x).map(|d| &d.op), Some(Op::Int(n)) if *n >= 0);
    match def_in(r, v).map(|d| &d.op) {
        Some(Op::Get(w, j)) if *w == var => Some(*j) == k,
        Some(Op::Get(w, j)) if k.is_some() => Some(*j) == k && grows_part(r, Some(*w), var, *j),
        Some(Op::Bin(mimic_syntax::ast::BinOp::Add, a, b)) => (grows(r, Some(*a), var, k) && nonneg(*b)) || (grows(r, Some(*b), var, k) && nonneg(*a)),
        Some(Op::If { then, els, .. }) => grows(r, then.result, var, k) && grows(r, els.result, var, k),
        _ => false,
    }
}

/// How a loop's `done` compares a counter with where it ends.
#[derive(Clone, Copy)]
enum Cmp {
    /// `c == n`
    Eq,
    /// `c >= n`
    Ge,
    /// `c > n`
    Gt,
}

/// A loop's `done` asking whether its state (`k` None) or the state's part
/// `k` has reached a number made before the loop: that number, and how.
fn counter_end(d: &Region, step: &Region, var: mimic_ir::Val, k: Option<u32>) -> Option<(mimic_ir::Val, Cmp)> {
    use mimic_syntax::ast::BinOp;
    let is_c = |x: mimic_ir::Val| match k {
        None => x == var,
        Some(k) => matches!(def_in(d, x).map(|i| &i.op), Some(Op::Get(w, j)) if *w == var && *j == k),
    };
    let (n, how) = match &def_in(d, d.result?)?.op {
        Op::Bin(BinOp::Eq, a, b) if is_c(*a) => (*b, Cmp::Eq),
        Op::Bin(BinOp::Eq, a, b) if is_c(*b) => (*a, Cmp::Eq),
        Op::Bin(BinOp::Ge, a, b) if is_c(*a) => (*b, Cmp::Ge),
        Op::Bin(BinOp::Le, a, b) if is_c(*b) => (*a, Cmp::Ge),
        Op::Bin(BinOp::Gt, a, b) if is_c(*a) => (*b, Cmp::Gt),
        Op::Bin(BinOp::Lt, a, b) if is_c(*b) => (*a, Cmp::Gt),
        _ => return None,
    };
    // (made before the loop: the same at every step)
    (n != var && def_in(d, n).is_none() && def_in(step, n).is_none()).then_some((n, how))
}

/// A loop's `done` (past a first question whether it broke, see
/// [`breaks_as`]) asking `not (s.k < n)`, `n` made before the loop: `n`.
/// In the step, part `k` is below it.
fn below_end(d: &Region, step: &Region, var: mimic_ir::Val, k: u32, n_parts: u32) -> Option<mimic_ir::Val> {
    use mimic_syntax::ast::{BinOp, UnOp};
    let r = breaks_as(d, var, n_parts).map_or(d, |(r, _)| r);
    let Op::Un(UnOp::Not, c) = &def_in(r, r.result?)?.op else { return None };
    let Op::Bin(BinOp::Lt, a, n) = &def_in(r, *c)?.op else { return None };
    let is_c = matches!(def_in(r, *a).or_else(|| def_in(d, *a)).map(|i| &i.op), Some(Op::Get(w, j)) if *w == var && *j == k);
    (is_c && def_in(d, *n).is_none() && def_in(r, *n).is_none() && def_in(step, *n).is_none()).then_some(*n)
}

/// Whether `m`, made in the step `r`, is the state (`k` None) or its part
/// `k` plus 1.
fn adds_one(r: &Region, m: mimic_ir::Val, var: mimic_ir::Val, k: Option<u32>) -> bool {
    use mimic_syntax::ast::BinOp;
    let is_c = |x: mimic_ir::Val| match k {
        None => x == var,
        Some(k) => matches!(def_in(r, x).map(|i| &i.op), Some(Op::Get(w, j)) if *w == var && *j == k),
    };
    let one = |x: mimic_ir::Val| matches!(def_in(r, x).map(|i| &i.op), Some(Op::Int(1)));
    matches!(def_in(r, m).map(|i| &i.op), Some(Op::Bin(BinOp::Add, a, b)) if (is_c(*a) && one(*b)) || (is_c(*b) && one(*a)))
}

/// Whether part `k` of the tuple `v` (of a loop's step `r`) grows from
/// the state `var`'s part `k` (see [`grows`]).
fn grows_part(r: &Region, v: Option<mimic_ir::Val>, var: mimic_ir::Val, k: u32) -> bool {
    let Some(v) = v else { return false };
    match def_in(r, v).map(|d| &d.op) {
        Some(Op::Make(xs)) => grows(r, xs.get(k as usize).copied(), var, Some(k)),
        Some(Op::If { then, els, .. }) => grows_part(r, then.result, var, k) && grows_part(r, els.result, var, k),
        _ => false,
    }
}

/// A loop's `done` asking first whether a part of the state (of `n`) is
/// true (it broke or returned: `if s.k { true } else { … }`): the region
/// asked otherwise, and `k`.
fn breaks_as(d: &Region, var: mimic_ir::Val, n: u32) -> Option<(&Region, u32)> {
    let last = d.insts.last()?;
    if d.result != Some(last.dst) {
        return None;
    }
    let Op::If { cond, then, els } = &last.op else { return None };
    if const_bool(then) != Some(true) {
        return None;
    }
    match d.insts.iter().find(|i| i.dst == *cond).map(|i| &i.op) {
        Some(Op::Get(w, j)) if *w == var && *j < n => Some((els, *j)),
        _ => None,
    }
}


/// For each function of the program, whether a call of it may lead to
/// another call of it before it returns: it is in a cycle of the call
/// graph (calling itself, or another function that comes back to it). A
/// function's lambdas count as its own code; a function named as a value
/// (`xs ¨ f`) counts as called where it is named; a call of a function
/// value not known when compiling (a parameter, a closure in a variable or
/// a field) may reach any function named as a value or holding a lambda
/// (a node of its own, below). Such a function keeps no list on its stack:
/// each frame would hold its blocks, and a deep recursion (in a worker's
/// 32 MB stack, or Linux's main thread) ran out.
fn cycles(p: &mimic_check::Program) -> Vec<bool> {
    use mimic_check::{FnKind, Resolved};
    use mimic_syntax::ast::ExprKind;
    let n = p.fns.len();
    // node n: whatever a function value not known when compiling may be
    let mut adj: Vec<Vec<usize>> = vec![Vec::new(); n + 1];
    let mut values: Vec<usize> = Vec::new();
    for (fid, f) in p.fns.iter().enumerate() {
        let FnKind::User(d) = &f.kind else { continue };
        let mut unknown = false;
        let mut lambda = false;
        let mut edges = Vec::new();
        let mut named = Vec::new();
        let mut callees: std::collections::HashSet<*const mimic_syntax::ast::Expr> = std::collections::HashSet::new();
        d.body.walk(&mut |x| match &x.kind {
            ExprKind::Call { callee, .. } => match callee.kind {
                ExprKind::Path(_) => {
                    callees.insert(&**callee as *const _);
                }
                ExprKind::Lambda { .. } => {}
                _ => unknown = true,
            },
            ExprKind::Lambda { .. } => lambda = true,
            ExprKind::Path(path) => match p.lookup(f.module, path) {
                Some(Resolved::Fn(g)) => {
                    if matches!(p.fns[g].kind, FnKind::User(_)) {
                        edges.push(g);
                        if !callees.contains(&(x as *const _)) {
                            named.push(g);
                        }
                    }
                }
                Some(_) => {}
                // (a local called as a function: a parameter or a closure)
                None => {
                    if callees.contains(&(x as *const _)) {
                        unknown = true;
                    }
                }
            },
            _ => {}
        });
        if unknown {
            edges.push(n);
        }
        if lambda {
            values.push(fid);
        }
        values.extend(named);
        adj[fid] = edges;
    }
    values.sort_unstable();
    values.dedup();
    adj[n] = values;
    // strongly connected components (Kosaraju, without recursion)
    let mut order = Vec::with_capacity(n + 1);
    let mut seen = vec![false; n + 1];
    for s in 0..=n {
        if seen[s] {
            continue;
        }
        seen[s] = true;
        let mut st = vec![(s, 0usize)];
        while let Some(&mut (v, ref mut k)) = st.last_mut() {
            if let Some(&w) = adj[v].get(*k) {
                *k += 1;
                if !seen[w] {
                    seen[w] = true;
                    st.push((w, 0));
                }
            } else {
                order.push(v);
                st.pop();
            }
        }
    }
    let mut radj: Vec<Vec<usize>> = vec![Vec::new(); n + 1];
    for (v, ws) in adj.iter().enumerate() {
        for &w in ws {
            radj[w].push(v);
        }
    }
    let mut comp = vec![usize::MAX; n + 1];
    let mut size = Vec::new();
    for &s in order.iter().rev() {
        if comp[s] != usize::MAX {
            continue;
        }
        let c = size.len();
        size.push(0usize);
        comp[s] = c;
        let mut st = vec![s];
        while let Some(v) = st.pop() {
            size[c] += 1;
            for &w in &radj[v] {
                if comp[w] == usize::MAX {
                    comp[w] = c;
                    st.push(w);
                }
            }
        }
    }
    (0..n).map(|v| size[comp[v]] > 1 || adj[v].contains(&v)).collect()
}

/// The list a map computed from its syntax may be written over, element by
/// element (each element read before its own is written, and no other):
/// `xs ¨ (x => …)` whose function does not name `xs`, or `⍳ (≢ xs) ¨ (i =>
/// …)` naming it only as `xs[i]`; neither name bound again inside.
fn ast_over(e: &mimic_syntax::ast::Expr) -> Option<&str> {
    use mimic_syntax::ast::ExprKind as K;
    use mimic_syntax::glyphs::Prim;
    let K::Prim { prim: Prim::Each, args } = &e.kind else { return None };
    let [src, f] = args.as_slice() else { return None };
    let K::Lambda { params, body } = &f.kind else { return None };
    let [p] = params.as_slice() else { return None };
    fn path1(x: &mimic_syntax::ast::Expr) -> Option<&str> {
        match &x.kind {
            mimic_syntax::ast::ExprKind::Path(v) if v.len() == 1 => Some(v[0].as_str()),
            _ => None,
        }
    }
    let (xs, by_index) = match &src.kind {
        K::Path(_) => (path1(src)?, false),
        K::Prim { prim: Prim::Iota, args } => match args.as_slice() {
            [n] => match &n.kind {
                K::Prim { prim: Prim::Len, args } if args.len() == 1 => (path1(&args[0])?, true),
                _ => return None,
            },
            _ => return None,
        },
        _ => return None,
    };
    if xs == p {
        return None;
    }
    // (names bound inside: a name of either shadowed somewhere is not
    // followed, so not written over)
    let mut bound = Vec::new();
    let mut ok = true;
    body.walk(&mut |x| match &x.kind {
        K::Lambda { params, .. } => bound.extend(params.iter().cloned()),
        K::Arms { .. } | K::Match { .. } => ok = false,
        K::Block(b) | K::Unsafe(b) => b.bound_names(&mut bound),
        K::If { then, .. } => then.bound_names(&mut bound),
        _ => {}
    });
    if !ok || bound.iter().any(|n| n == xs || n == p) {
        return None;
    }
    // every mention of `xs`: none, or (by index) `xs[i]` alone
    let (mut named, mut at_i) = (0usize, 0usize);
    body.walk(&mut |x| match &x.kind {
        K::Path(v) if v.len() == 1 && v[0] == xs => named += 1,
        K::Index { base, index } if path1(base) == Some(xs) && path1(index) == Some(p.as_str()) => at_i += 1,
        _ => {}
    });
    (named == if by_index { at_i } else { 0 }).then_some(xs)
}

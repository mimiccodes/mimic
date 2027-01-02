//! Lowering from the checked syntax tree to the IR, one function
//! specialisation at a time. Anything outside what the IR covers yet gives
//! `None`: the function then takes today's code generator.

use crate::{Function, Inst, Op, Region, Tree, Ty, Val};
use mimic_check::types::{Spec, id};
use mimic_check::{FnId, FnKind, Program, Resolved};
use mimic_syntax::ast::{Arm, BinOp, Block, Expr, ExprKind, Pattern, Stmt, UnOp};
use mimic_syntax::glyphs::Prim;

/// A piece of a `concat` made as one list (see `Lower::join_pieces`).
enum JoinPiece<'e> {
    Whole(&'e Expr),
    Take(&'e Expr, &'e Expr),
    Drop(&'e Expr, &'e Expr),
    Short(&'e Expr, u32),
    /// `bytes::from([x, y, …])` in a join of bytes: each number a byte
    Nums(&'e [Expr]),
}

/// The first value number a lazy `let` stands for in `env` (lower ones are
/// values): `LAZY + k` is `Lower::lazies[k]`.
const LAZY: u32 = u32::MAX / 2;

/// A lazy `let`: its expression, the variables it reads, and the lazy lets
/// it reads (indices into `Lower::lazies`).
struct Lazy {
    name: String,
    ty: Ty,
    expr: *const Expr,
    uses: Vec<(String, Val, Ty)>,
    deps: Vec<usize>,
    /// Computed only where it is read, on the right of an `and` / `or`
    /// ([`Lower::sink_lazy`]): not one the old path fuses into what reads
    /// it, so never expanded into the IR's own maps; what reads it is left
    /// to the old path with it.
    sunk: bool,
}

struct Lower<'a> {
    p: &'a Program,
    hints: &'a mut dyn crate::Hints,
    lazies: Vec<Lazy>,
    module: mimic_check::ModId,
    spec: std::rc::Rc<Spec>,
    /// The function lowered, and how many calls deep inlining is now.
    fid: FnId,
    inline_depth: u32,
    next: u32,
    /// The type of every value so far, by number.
    types: Vec<Ty>,
    /// Every name the function binds anywhere (parameters, lets, lambda
    /// and pattern names): one of them read by an embedded expression must
    /// have an IR value.
    local_names: Vec<String>,
    /// Variables in scope, innermost last.
    env: Vec<(String, Val, Ty)>,
    /// Set when an expression left to the old path would take over a
    /// variable (see [`Lower::takes_var`]): the whole function stays there.
    bail: bool,
    /// The first expression neither the IR nor an embed could take (for
    /// `MIMIC_IR=why`).
    miss: Option<String>,
    /// The bodies lowered in place so far (see [`Function::inlined`]), and
    /// the one being lowered now (0: the function's own; else 1 + its
    /// entry), with the functions it is inside (none inlined twice).
    inlined: Vec<(FnId, std::rc::Rc<Spec>)>,
    ctx: u32,
    inside: Vec<FnId>,
    /// A function returning a tuple that holds values on the heap: the
    /// tuple written as its body's last expression, and its type (made as
    /// the code generator makes a tuple, a record of its own kind).
    tail_tuple: Option<(*const Expr, mimic_check::types::Ty)>,
    /// Lowering a loop's step: a call there handed a record (`took(s, p,
    /// 4)`) has its body lowered in place too, so the state stays the
    /// step's own value.
    in_step: u32,
    /// The keys `if has(m, k) { … }` found, while its branch is lowered:
    /// the map, the key (a variable's value, or a whole number written
    /// out), the entry [`Op::MapFind`] gave and the map's type. `m[k]` in
    /// the branch, `m` and `k` still these values, is that entry's value.
    found: Vec<(Val, Result<Val, i64>, Val, mimic_check::types::Ty)>,
    /// A function calling itself last may be lowered as a loop when
    /// inlined in a step ([`Lower::tail_loop`]); off on a second try.
    tail_loops: bool,
    /// The functions being lowered as such loops, innermost last: the
    /// function, its record's own field count, and the next states made
    /// where it calls itself.
    tail_self: Vec<(FnId, u32, usize, Vec<Val>, TailShape)>,
    /// Where the last body lowered in place starts in its region (after
    /// its arguments).
    body_at: usize,
    /// the statements being lowered are the rest of the function's own
    /// body (a `return` in a `let … else` leaves the function from here)
    top: bool,
    /// the expression giving the function's result from its own body (the
    /// tail of statements that were `top`): an `if` or `match` there gives
    /// each branch's value as the function's, so its branches are `top` too
    tail_top: *const Expr,
    /// The states of loops over a tuple on the heap kept as its parts
    /// ([`Lower::parts_loop`]), innermost last: the lambda's name for the
    /// state is read through these, never a value of its own.
    virt: Vec<Virt>,
    /// what the function returns (a `return` inside a loop carries it)
    ret: Ty,
    /// What follows a statement `if` or block of the function's own body
    /// that holds a `return` ([`Lower::ret_stmt`]), innermost last: lowered
    /// at the end of each of its branches, so each gives the function's
    /// result. `rets`: how many such statements were lowered (each copies
    /// what follows it).
    cont: Vec<Cont>,
    rets: u32,
    /// The parameters the function takes over (owned, [`Op::Take`]): a
    /// `match` on one rebuilding the variant it matched writes the new
    /// fields into the matched node ([`Lower::rebuilt`]).
    taken: Vec<Val>,
    /// The builds of a variant that write into the node a `match` arm
    /// matched ([`Lower::rebuilt`]), each with that node.
    rebuild: Vec<(*const Expr, Val)>,
    /// The short lists of a length known only when running bound by a
    /// `let` ([`Lower::counted_let`]): each a value kept in registers,
    /// its length then its numbers (see [`crate::Change::Short`]).
    counted: Vec<Val>,
    /// Slices of byte lists read in place ([`Lower::view_let`]): never
    /// made, each read through its list, offset and length.
    views: Vec<View>,
    /// Views made lists where they are read whole, each with its view's
    /// key: one made in a loop its view is not ([`loop_copies`]) makes the
    /// function lowered again without that view.
    made: Vec<(Val, usize)>,
    /// The views not to make (their keys): the bytes made a list once where
    /// they are named, as without views.
    deny: std::collections::HashSet<usize>,
    /// The scrutinees of `match (a, b) { … }` written as a tuple of values
    /// on the heap and others (`(method, path)` of texts): each a marker
    /// value never made, standing for its parts, which tuple patterns test
    /// and bind one by one. No tuple is made ([`Lower::match_parts`]).
    tuples: Vec<(Val, Vec<(Val, Ty)>)>,
    /// The body's last expression when it is of a type known only when
    /// running and the function returns another: embedded whole as that
    /// type, the old path converting it as it does a return.
    tail_as: Option<(*const Expr, Ty)>,
    /// The calls of a run of independent `let`s the old path runs in
    /// parallel ([`crate::Hints::fork_run`]): each `let` embedded, the
    /// first one's embedding starting them all.
    forking: Vec<*const Expr>,
    /// The `let`s (their ids) the old path keeps as text views, a text
    /// only looked into ([`crate::Hints::view_lets_of`]): bound to a
    /// [`Ty::View`] here too where every text it points into lives on.
    view_lets: std::collections::HashSet<usize>,
    /// Each view's texts it points into (as an embedding's uses): read by
    /// every expression that reads the view, so they outlive it.
    view_src: std::collections::HashMap<u32, Vec<(String, Val, Ty)>>,
    /// A `let` the old path keeps as a view made a text here instead.
    view_missed: bool,
}

/// `let v = b[lo ‥ hi]` of bytes whose every read is `≢ v` or `v[i]`: the
/// list `base` read from `off` for `len` elements, no list made. In scope
/// while the environment holds its marker entry at `marker`.
struct View {
    name: String,
    base: Val,
    off: Val,
    len: Val,
    el: mimic_check::types::El,
    marker: usize,
    /// what names it to [`Lower::deny`]: a parameter's number, or the
    /// address of the `let`'s value
    key: usize,
}

/// The environment's marker entry of a view (no program name has it).
fn view_marker(k: usize) -> String {
    format!("\u{1}view{k}")
}

/// The kind of element a view of the list `t` reads.
fn view_el(t: Ty) -> mimic_check::types::El {
    match t {
        Ty::List(mimic_check::types::Ty::Arr(el, _)) => el,
        _ => mimic_check::types::El::U8,
    }
}

/// What stops the program when a view of the list `b` is read outside it.
fn view_bounds(b: Val, types: &[Ty]) -> &'static str {
    if view_el(types[b.0 as usize]) == mimic_check::types::El::U8 { "index out of bounds for the length of the bytes read" } else { "index out of bounds for the length of the slice read" }
}

/// What follows a statement holding a `return` (see [`Lower::cont`]): its
/// statements and tail (null for none), where they are written, and the
/// `floor` of the statements they belong to.
#[derive(Clone, Copy)]
struct Cont {
    stmts: *const [Stmt],
    tail: *const Expr,
    span: mimic_syntax::Span,
    floor: usize,
}

/// A loop's state, a tuple on the heap, kept as its parts (see
/// [`Lower::parts_loop`]): `name` (bound at `mark` in the environment)
/// reads them, taken in the step (`parts`), read in place in `done`.
struct Virt {
    name: String,
    mark: usize,
    var: Val,
    tt: mimic_check::types::Ty,
    tys: Vec<Ty>,
    parts: Option<Vec<Val>>,
}

/// The IR of `fid` specialised as `spec`, if the IR covers all of it.
/// `takes`: the parameters it takes over (owned here).
pub fn function(p: &Program, fid: FnId, spec: std::rc::Rc<Spec>, takes: &[bool], hints: &mut dyn crate::Hints) -> Option<Function> {
    NEVER.set(0);
    let f = function_once(p, fid, spec.clone(), takes, hints);
    // (left to the old path only for a `panic(…)` given as a value: again,
    // that call embedded as giving nothing)
    if f.is_none() && NEVER.get() == 1 {
        NEVER.set(2);
        let g = function_once(p, fid, spec, takes, hints);
        NEVER.set(0);
        return g;
    }
    NEVER.set(0);
    f
}

thread_local! {
    /// An expression typed `never` (`panic(…)`) met where a value is
    /// embedded: 0 not met, 1 met and not taken (the function is lowered
    /// again, taking it), 2 taken, as giving nothing ([`Lower::embed_here`]).
    static NEVER: std::cell::Cell<u8> = const { std::cell::Cell::new(0) };
}

fn function_once(p: &Program, fid: FnId, spec: std::rc::Rc<Spec>, takes: &[bool], hints: &mut dyn crate::Hints) -> Option<Function> {
    // a loop made of a function calling itself, inlined in a step, is
    // kept only where its record stays in registers; else lowered again
    // without (the call left as it was)
    let none = std::collections::HashSet::new();
    let mut made = Vec::new();
    let f = match function_with(p, fid, spec.clone(), takes, hints, true, &[], &none, &mut made) {
        Err(()) => function_with(p, fid, spec.clone(), takes, hints, false, &[], &none, &mut made).ok().flatten(),
        Ok(f) => f,
    };
    again(f, made, &mut |deny, made| function_with(p, fid, spec.clone(), takes, hints, false, &[], deny, made).ok().flatten())
}

/// A function lowered again, with fewer views, while a view is made a list
/// inside a loop it is not in (every pass would copy it: the copy is made
/// once where the view is named instead, as without views).
fn again(mut f: Option<Function>, mut made: Vec<(Val, usize)>, lower: &mut dyn FnMut(&std::collections::HashSet<usize>, &mut Vec<(Val, usize)>) -> Option<Function>) -> Option<Function> {
    let mut deny = std::collections::HashSet::new();
    for _ in 0..8 {
        let Some(g) = &f else { return None };
        let bad = loop_copies(g, &made);
        if bad.is_empty() || bad.iter().all(|k| deny.contains(k)) {
            return f;
        }
        deny.extend(bad);
        made.clear();
        f = lower(&deny, &mut made);
    }
    None
}

/// The keys of the views made lists (`made`) inside a loop that reads the
/// same view on every pass (the list, offset and length all from outside
/// it).
fn loop_copies(f: &Function, made: &[(Val, usize)]) -> Vec<usize> {
    fn defs(r: &Region, out: &mut std::collections::HashSet<Val>) {
        for i in &r.insts {
            out.insert(i.dst);
            if let Op::Loop { var, index, .. } = &i.op {
                out.insert(*var);
                out.extend(*index);
            }
            for g in i.op.regions() {
                defs(g, out);
            }
        }
    }
    fn walk(r: &Region, loops: &mut Vec<std::collections::HashSet<Val>>, made: &[(Val, usize)], out: &mut Vec<usize>) {
        for i in &r.insts {
            if let Op::Join(ps) = &i.op
                && let [crate::Piece::Part(b, o, n)] = ps.as_slice()
                && let Some((_, k)) = made.iter().find(|(v, _)| *v == i.dst)
                && loops.iter().any(|l| !l.contains(b) && !l.contains(o) && !l.contains(n))
                && !out.contains(k)
            {
                out.push(*k);
            }
            if let Op::Loop { .. } = &i.op {
                let mut inside = std::collections::HashSet::new();
                defs(&Region { insts: vec![i.clone()], result: None }, &mut inside);
                inside.remove(&i.dst);
                loops.push(inside);
                for g in i.op.regions() {
                    walk(g, loops, made, out);
                }
                loops.pop();
            } else {
                for g in i.op.regions() {
                    walk(g, loops, made, out);
                }
            }
        }
    }
    if made.is_empty() {
        return Vec::new();
    }
    let mut out = Vec::new();
    walk(&f.body, &mut Vec::new(), made, &mut out);
    out
}

/// The IR of `fid`'s version over views of bytes ([`crate::views`]): each
/// parameter `views` marks is the list a view reads (lent), and after the
/// parameters come each view's offset and length, in order. Never lowered
/// as a loop of its own calls.
pub fn function_views(p: &Program, fid: FnId, spec: std::rc::Rc<Spec>, takes: &[bool], views: &[bool], hints: &mut dyn crate::Hints) -> Option<Function> {
    let takes: Vec<bool> = takes.iter().enumerate().map(|(i, t)| *t && !views.get(i).copied().unwrap_or(false)).collect();
    let mut made = Vec::new();
    let f = function_with(p, fid, spec.clone(), &takes, hints, false, views, &std::collections::HashSet::new(), &mut made).ok().flatten();
    again(f, made, &mut |deny, made| function_with(p, fid, spec.clone(), &takes, hints, false, views, deny, made).ok().flatten())
}

/// `Err`: lowered with a loop made of a function calling itself that would
/// not stay in registers (try again without).
#[allow(clippy::too_many_arguments)]
fn function_with(
    p: &Program,
    fid: FnId,
    spec: std::rc::Rc<Spec>,
    takes: &[bool],
    hints: &mut dyn crate::Hints,
    tail_loops: bool,
    views: &[bool],
    deny: &std::collections::HashSet<usize>,
    made: &mut Vec<(Val, usize)>,
) -> Result<Option<Function>, ()> {
    let FnKind::User(decl) = &p.fns[fid].kind else { return Ok(None) };
    let miss = |why: &str| {
        // (not where it is lowered again, a `panic` as a value taken)
        if crate::why() && NEVER.get() != 1 {
            eprintln!("mimic: IR: `{}` stays on the old path: {why}", p.fn_path(fid).join("::"));
        }
        if crate::copies::on() {
            crate::copies::missed(p, fid, why);
        }
        None
    };
    let mut params = Vec::new();
    for (prm, t) in decl.params.iter().zip(&spec.params) {
        let Some(it) = Ty::of(p, *t) else { return Ok(miss(&format!("parameter `{}` is of type `{}`", prm.name, mimic_check::types::show(p, *t)))) };
        params.push((prm.name.clone(), it));
    }
    // (a tuple holding values on the heap, written out as the body's last
    // expression: a record of its own kind, `encode`'s `(bytes, counts)`)
    let tail_tuple = match (spec.ret, decl.body.tail.as_deref()) {
        (mimic_check::types::Ty::Tup(tt), Some(t @ Expr { kind: ExprKind::Tuple(xs), .. }))
            if crate::heap_tuple(p, spec.ret).is_some() && mimic_check::types::tuple_elems(tt).len() == xs.len() =>
        {
            Some((t as *const Expr, spec.ret))
        }
        _ => None,
    };
    // (one written in the branches of an `if` or `match`, `find`'s `(parent,
    // i)` and `(compressed, root)`: in the version giving parts the code
    // generator gives each branch's tuple as its parts, as the old path does,
    // not made on the heap and taken apart (a union-find's `find` was 9× the
    // instructions so); `MIMIC_IR_BRANCH_PARTS=0` leaves it to the old path)
    if tail_tuple.is_none() && crate::heap_tuple(p, spec.ret).is_some() && !crate::branch_parts() {
        return Ok(miss("it returns a tuple holding values on the heap from its branches"));
    }
    let ret = match (Ty::of(p, spec.ret), tail_tuple) {
        (Some(t), _) => t,
        (None, Some(_)) => Ty::Rec(spec.ret),
        (None, None) => return Ok(miss(&format!("it returns a `{}`", mimic_check::types::show(p, spec.ret)))),
    };
    // (a run of independent calls the old path runs in parallel: started
    // by the IR's first embedding of them, see `forking`)
    if starts_task(hints, &decl.body) {
        return Ok(miss("the old path starts some of its calls as tasks"));
    }
    let mut local_names: Vec<String> = decl.params.iter().map(|q| q.name.clone()).collect();
    decl.body.bound_names(&mut local_names);
    let mut l = Lower { p, hints, lazies: Vec::new(), module: p.fns[fid].module, spec: spec.clone(), fid, inline_depth: 0, next: 0, types: Vec::new(), local_names, env: Vec::new(), bail: false, miss: None, inlined: Vec::new(), ctx: 0, inside: Vec::new(), tail_tuple: None, in_step: 0, found: Vec::new(), tail_loops, tail_self: Vec::new(), top: false, tail_top: std::ptr::null(), body_at: 0, virt: Vec::new(), ret, cont: Vec::new(), rets: 0, counted: Vec::new(), taken: Vec::new(), rebuild: Vec::new(), views: Vec::new(), made: Vec::new(), deny: deny.clone(), tuples: Vec::new(), tail_as: None, forking: Vec::new(), view_lets: std::collections::HashSet::new(), view_src: std::collections::HashMap::new(), view_missed: false };
    l.tail_tuple = tail_tuple;
    let mut body = Region::default();
    let mut pvals = Vec::new();
    for (i, (name, t)) in params.iter().enumerate() {
        let op = if takes.get(i).copied().unwrap_or(false) {
            // (taken over: a value on the heap the function owns)
            if !matches!(t, Ty::List(_) | Ty::Rec(_)) {
                return Ok(miss(&format!("parameter `{name}` is taken over but not on the heap")));
            }
            Op::Take(i as u32)
        } else {
            Op::Param(i as u32)
        };
        let take = matches!(op, Op::Take(_));
        let v = l.emit(&mut body, *t, op, decl.span);
        if take {
            l.taken.push(v);
        }
        pvals.push(v);
        if views.get(i).copied().unwrap_or(false) {
            // (a view: its marker, the name bound below)
            continue;
        }
        l.env.push((name.clone(), v, *t));
    }
    // each view's offset and length, after the parameters
    let n = params.len() as u32;
    let mut q = 0u32;
    for (i, on) in views.iter().enumerate() {
        if !on {
            continue;
        }
        let Some(&base) = pvals.get(i) else { return Ok(None) };
        let off = l.emit(&mut body, Ty::I64, Op::Param(n + 2 * q), decl.span);
        let len = l.emit(&mut body, Ty::I64, Op::Param(n + 2 * q + 1), decl.span);
        let bt = l.types[base.0 as usize];
        q += 1;
        // (`--verify-opt`: the view handed here lies inside its list, as
        // the caller's choice to hand a view rather than a list assumes)
        if crate::verify_opt() {
            let s = decl.span;
            let (zero, whole) = (l.emit(&mut body, Ty::I64, Op::Int(0), s), l.emit(&mut body, Ty::I64, Op::Len(base), s));
            let end = l.emit(&mut body, Ty::I64, Op::Bin(BinOp::Add, off, len), s);
            let parts = [Op::Bin(BinOp::Lt, off, zero), Op::Bin(BinOp::Lt, len, zero), Op::Bin(BinOp::Gt, end, whole)];
            let mut bad = None;
            for op in parts {
                let b = l.emit(&mut body, Ty::Bool, op, s);
                bad = Some(match bad {
                    Some(a) => l.emit(&mut body, Ty::Bool, Op::Bin(BinOp::Or, a, b), s),
                    None => b,
                });
            }
            let msg = format!("--verify-opt: views: the slice handed to `{}` as `{}` (read in place, not copied) lies outside its list (at line {}:{})", p.fn_path(fid).join("::"), params[i].0, s.line, s.col);
            l.emit(&mut body, Ty::Unit, Op::Check(bad.unwrap(), Box::leak(msg.into_boxed_str())), s);
        }
        if deny.contains(&i) {
            // (read whole in a loop: made a list once, here)
            let c = l.emit(&mut body, bt, Op::Join(vec![crate::Piece::Part(base, off, len)]), decl.span);
            l.env.push((params[i].0.clone(), c, bt));
            continue;
        }
        let k = l.views.len();
        l.env.push((view_marker(k), base, bt));
        l.views.push(View { name: params[i].0.clone(), base, off, len, el: view_el(bt), marker: l.env.len() - 1, key: i });
    }
    for k in 0..q {
        params.push((format!("\u{1}off{k}"), Ty::I64));
        params.push((format!("\u{1}len{k}"), Ty::I64));
    }
    // a function calling itself last whose record stays in registers: its
    // body the loop itself (`tally(img, end, c)`, a histogram's count)
    let own = if tail_loops {
        let binds = l.env.clone();
        l.tail_loop_shape(fid, decl, &binds, ret).map(|shape| (binds, shape))
    } else {
        None
    };
    if let Some((binds, shape)) = own {
        let tail = decl.body.tail.as_deref();
        let names = l.local_names.clone();
        let marks = undo_marks(body.insts.len(), l.env.len(), l.inlined.len());
        let spec_rc = l.spec.clone();
        if let Some(t) = tail
            && let Some(r) = l.tail_loop(&mut body, t, fid, spec_rc, binds, names, shape, ret, marks, true)
            && !l.bail
        {
            body.result = Some(r);
            let mut f = Function { name: p.fn_path(fid).join("::"), params, ret, body, values: l.next, inlined: l.inlined, stack: Vec::new(), ret_block: None };
            if let Err(e) = passes(&mut f, false, fid, &spec, l.hints) {
                miss(&e);
                return Err(());
            }
            if !crate::tail_loops_ok(&f, &mut |tid| l.hints.reg_record(tid)) {
                return Err(());
            }
            if crate::copies::on() {
                crate::copies::scan(p, fid, &f);
            }
            *made = std::mem::take(&mut l.made);
            return Ok(Some(f));
        }
        return Err(());
    }
    l.top = true;
    // (the texts the old path keeps as views, block by block)
    if crate::text_views_on() {
        each_block(&decl.body, &mut |b| {
            let ids = l.hints.view_lets_of(b);
            l.view_lets.extend(ids);
        });
    }
    // (`flatten`'s `[?]` in a function returning `[T]`, `Node[_]` where
    // `Node[Msg]` is returned: converted where it is given back, as the
    // old path does)
    if let Some(t) = decl.body.tail.as_deref()
        && ret != Ty::Unit
        && l.ty(t).is_some_and(|tt| looser(tt, ret))
    {
        l.tail_as = Some((t as *const Expr, ret));
    }
    let Some(r) = l.block(&mut body, &decl.body) else {
        let at = l.miss.take().unwrap_or_else(|| "a statement it does not cover".into());
        return Ok(miss(&at));
    };
    if l.bail {
        return Ok(miss("an expression left to the old path would take over a variable"));
    }
    // what the body gives must be what the function returns (a record in
    // registers put on the heap as the function's plain record)
    let r = if l.regs_to_rec(l.types[r.0 as usize], ret) {
        match l.rec_of_regs(&mut body, r, ret, decl.body.span) {
            Some(v) => v,
            None => return Ok(miss("its body gives another type than it returns")),
        }
    } else {
        r
    };
    let mut rt = l.types[r.0 as usize];
    // (an f32 where an f64 is returned: widened, exactly, as the old
    // path does)
    let mut r = r;
    if rt == Ty::F32 && ret == Ty::F64 {
        r = l.emit(&mut body, ret, Op::Convert(r), decl.body.span);
        rt = ret;
    }
    if ret != Ty::Unit && rt != ret {
        return Ok(miss("its body gives another type than it returns"));
    }
    body.result = Some(r);
    let mut f = Function { name: p.fn_path(fid).join("::"), params, ret, body, values: l.next, inlined: l.inlined, stack: Vec::new(), ret_block: None };
    if let Err(e) = passes(&mut f, true, fid, &spec, l.hints) {
        return Ok(miss(&e));
    }
    if tail_loops && !crate::tail_loops_ok(&f, &mut |tid| l.hints.reg_record(tid)) {
        return Err(());
    }
    // (only of expressions left to the old path, where the old path keeps
    // texts as views, `url`'s `parts`: through the IR each text was made,
    // 15% more instructions; left to it where the IR did not keep one as
    // a view too)
    if !crate::worth_as(&f, false) && (l.view_missed || (!crate::text_views_on() && l.hints.text_views(&decl.body))) {
        return Ok(miss("it only leaves expressions to the old path, which keeps its texts as views (not in the IR yet)"));
    }
    // (a loop gathering its state with an associative operator: the IR
    // runs it over the cores, assoc.rs, which the old path does not)
    if !crate::worth(&f) && !crate::assoc::worth(&f, &mut |g| l.hints.pure_fn(g)) {
        // (where: the first expression left to it)
        fn first_embed(r: &Region) -> Option<mimic_syntax::Span> {
            for i in &r.insts {
                if let Op::Embed { expr, .. } = &i.op {
                    // SAFETY: the syntax tree outlives the compile
                    return Some(unsafe { &**expr }.span);
                }
                for g in i.op.regions() {
                    if let Some(s) = first_embed(g) {
                        return Some(s);
                    }
                }
            }
            None
        }
        let at = first_embed(&f.body).map(|s| format!(" (the first at line {}:{})", s.line, s.col)).unwrap_or_default();
        return Ok(miss(&format!("it only leaves expressions to the old path, which compiles them as well on its own{at}")));
    }
    if crate::copies::on() {
        crate::copies::scan(p, fid, &f);
    }
    *made = std::mem::take(&mut l.made);
    Ok(Some(f))
}

/// Whether a value of IR type `a` is one of `b` less known: of a type
/// known only when running, or an instance of the same generic union
/// with type arguments not known where `b` knows them (`Node[_]` for
/// `Node[Msg]`, a list of them for a list of the other). The old path
/// converts it where it is given as `b`.
fn looser(a: Ty, b: Ty) -> bool {
    use mimic_check::types::{El, Ty as C};
    match (a, b) {
        _ if a == b => false,
        (Ty::Rec(C::Dyn | C::Arr(El::Dyn, 0)), _) => true,
        _ => union_args(a, b, false),
    }
}

/// Whether `a` and `b` are instances of the same generic union (or lists
/// of them) whose type arguments differ only where one side's is not
/// known (`Node[_]` and `Node[Msg]`, either way): laid out the same, the
/// fields of a type parameter boxed.
fn unions_alike(a: Ty, b: Ty) -> bool {
    union_args(a, b, true)
}

/// [`unions_alike`]; `either`: the argument not known may be on either
/// side (else only on `a`'s).
fn union_args(a: Ty, b: Ty, either: bool) -> bool {
    use mimic_check::types::{El, Ty as C};
    let unknown = |t: &C| matches!(t, C::Dyn | C::Never);
    let same = |x: u32, y: u32| {
        let (ax, ay) = (mimic_check::types::obj_args(x), mimic_check::types::obj_args(y));
        x != y
            && mimic_check::types::obj_tid(x) == mimic_check::types::obj_tid(y)
            && ax.len() == ay.len()
            && ax.iter().zip(&ay).all(|(p, q)| p == q || unknown(p) || (either && unknown(q)))
    };
    match (a, b) {
        (Ty::Rec(C::Obj(x)), Ty::Rec(C::Obj(y))) | (Ty::List(C::Arr(El::Obj(x), 0)), Ty::List(C::Arr(El::Obj(y), 0))) => same(x, y),
        _ => false,
    }
}

/// The passes over a function just lowered ([`crate::PASSES`]; `join`
/// only where `joins`), each left out when MIMIC_IR_SKIP names it and the
/// function verified after each when [`crate::verify_each`]. `Err`: what
/// failed, after which pass (with MIMIC_IR_VERIFY=1 the build stops there:
/// the compiler's own mistake).
fn passes(f: &mut Function, joins: bool, fid: FnId, spec: &std::rc::Rc<Spec>, hints: &mut dyn crate::Hints) -> Result<(), String> {
    let run = |f: &mut Function, hints: &mut dyn crate::Hints| -> Result<(), String> {
        if crate::verify_each().0 {
            crate::verify(f).map_err(|e| format!("as lowered: {e}"))?;
        }
        crate::run_pass(f, "fuse", crate::fuse::function)?;
        crate::run_pass(f, "append", crate::append::function)?;
        crate::run_pass(f, "sink", crate::sink::function)?;
        crate::run_pass(f, "reuse", |f| crate::reuse::function(f, &mut |g| hints.pure_fn(g)))?;
        crate::run_pass(f, "fold", crate::fold::function)?;
        if joins {
            crate::run_pass(f, "join", crate::join::function)?;
        }
        crate::run_pass(f, "own", crate::own::function)?;
        crate::run_pass(f, "escape", |f| escape(f, fid, spec.clone(), hints))
    };
    run(f, hints).map_err(|e| {
        let e = format!("the IR check failed {e}");
        if crate::verify_each().1 {
            panic!("internal compiler error: {e}");
        }
        eprintln!("mimic: {e}; compiling `{}` without the IR", f.name);
        e
    })
}

/// The lists of `f` (function `fid`) that live on its stack
/// ([`crate::escape`]), the purity of what they are lent to asked of the
/// code generator.
fn escape(f: &mut Function, fid: FnId, spec: std::rc::Rc<Spec>, hints: &mut dyn crate::Hints) {
    struct Fx<'a> {
        hints: &'a mut dyn crate::Hints,
        at: Vec<(FnId, std::rc::Rc<Spec>)>,
    }
    impl crate::escape::Effects for Fx<'_> {
        fn pure_fn(&mut self, f: FnId) -> bool {
            self.hints.pure_fn(f)
        }
        fn pure_expr(&mut self, ctx: u32, e: &Expr) -> bool {
            let Some((at, spec)) = self.at.get(ctx as usize) else { return false };
            self.hints.pure_expr(*at, spec, e)
        }
        fn lends(&mut self, ctx: u32, site: usize, i: usize) -> bool {
            let Some((at, spec)) = self.at.get(ctx as usize) else { return false };
            self.hints.lends(*at, spec, site, i)
        }
        fn ret_block(&mut self, ctx: u32, site: usize) -> Option<u64> {
            let (at, spec) = self.at.get(ctx as usize)?;
            self.hints.ret_block(*at, spec, site)
        }
        fn reg_record(&mut self, tid: usize) -> bool {
            self.hints.reg_record(tid)
        }
    }
    let budget = hints.stack_budget();
    // (a recursive function: every frame would hold its blocks)
    if budget == 0 || hints.in_cycle(fid) {
        return;
    }
    let at = std::iter::once((fid, spec)).chain(f.inlined.iter().cloned()).collect();
    crate::escape::function(f, budget, &mut Fx { hints, at });
}

/// Whether the old path runs some statements of a block of `body` apart
/// (see [`crate::Hints::runs_apart`]).
fn runs_apart(hints: &mut dyn crate::Hints, body: &Block) -> bool {
    apart_by(body, &mut |stmts| hints.runs_apart(stmts))
}

/// Whether a block of `body`'s (see [`runs_apart`]) starts a call as a task.
fn starts_task(hints: &mut dyn crate::Hints, body: &Block) -> bool {
    apart_by(body, &mut |stmts| hints.starts_task(stmts))
}

/// `f` for `body` and each block inside it (of expressions, loops and
/// `let … else`), not those of lambdas: each once. (One walk finds the
/// blocks of expressions at every depth; walking each of those again for
/// the blocks inside it was exponential in how deeply they nest:
/// `run/deep_blocks`, 20 deep, never finished compiling.)
fn each_block(body: &Block, f: &mut dyn FnMut(&Block)) {
    let mut in_lambda: std::collections::HashSet<usize> = std::collections::HashSet::new();
    body.walk(&mut |e| {
        if let ExprKind::Lambda { body: lb, .. } = &e.kind {
            lb.walk(&mut |y| {
                in_lambda.insert(id(y));
            });
        }
    });
    let mut blocks: Vec<*const Block> = vec![body as *const Block];
    body.walk(&mut |e| {
        if in_lambda.contains(&id(e)) {
            return;
        }
        if let ExprKind::Block(x) | ExprKind::Unsafe(x) | ExprKind::If { then: x, .. } | ExprKind::Arms { body: x, .. } = &e.kind {
            blocks.push(x as *const Block);
        }
    });
    // (and the blocks of statements: loops' bodies, `let … else`'s)
    let mut seen: std::collections::HashSet<usize> = std::collections::HashSet::new();
    let mut k = 0;
    while k < blocks.len() {
        let b = blocks[k];
        k += 1;
        if !seen.insert(b as usize) {
            continue;
        }
        // SAFETY: the syntax tree outlives the lowering
        let b = unsafe { &*b };
        for st in &b.stmts {
            if let Stmt::While { body: x, .. } | Stmt::LetElse { els: x, .. } = st {
                blocks.push(x as *const Block);
            }
        }
        f(b);
    }
}

/// Whether `test` holds for the statements of a block of `body`'s.
fn apart_by(body: &Block, test: &mut dyn FnMut(&[Stmt]) -> bool) -> bool {
    // every block: the body, those of expressions, and the `else` blocks
    // of `let … else` (statements, not expressions), at any depth
    let mut todo: Vec<&Block> = vec![body];
    let mut seen = 0;
    while seen < todo.len() {
        let b = todo[seen];
        seen += 1;
        if test(&b.stmts) {
            return true;
        }
        for st in &b.stmts {
            if let Stmt::LetElse { els, .. } = st {
                todo.push(els);
            }
        }
        // the blocks directly inside this one's expressions (deeper ones
        // are reached from those)
        let mut inner: Vec<&Block> = Vec::new();
        b.walk(&mut |e| {
            if let ExprKind::Block(x) | ExprKind::Unsafe(x) | ExprKind::If { then: x, .. } | ExprKind::Arms { body: x, .. } = &e.kind {
                inner.push(unsafe { &*(x as *const Block) });
            }
        });
        for x in inner {
            if !todo.iter().any(|t| std::ptr::eq(*t, x)) {
                todo.push(x);
            }
        }
    }
    false
}

impl Lower<'_> {
    /// Whether `e` is a one-parameter lambda the checker typed `param → ret`.
    fn lambda_is(&self, e: &Expr, param: Ty, ret: Ty) -> bool {
        let ExprKind::Lambda { params, .. } = &e.kind else { return false };
        if params.len() != 1 {
            return false;
        }
        match self.spec.lambdas.get(&id(e)) {
            Some((pts, rt)) => pts.len() == 1 && Ty::of(self.p, pts[0]) == Some(param) && Ty::of(self.p, *rt) == Some(ret),
            None => false,
        }
    }

    /// The arms from the first on, matched against `v` (of type `vt`); the
    /// match gives `ty`.
    fn arms(&mut self, r: &mut Region, v: Val, vt: Ty, arms: &[Arm], ty: Ty, e: &Expr) -> Option<Val> {
        let arm = &arms[0];
        // (the last arm of a match on a union: the checker has every case
        // covered, so it matches whatever is left)
        let test = if arms.len() == 1 && self.own_union_ty(vt) && arm.guard.is_none() { None } else { self.arm_test(r, v, vt, arm)? };
        let mark = self.env.len();
        let out = match test {
            // always matches: this arm, whatever follows
            None => {
                self.bind(r, v, vt, &arm.pat)?;
                let x = self.arm_body(r, v, vt, arm);
                self.env.truncate(mark);
                x?
            }
            Some(c) => {
                if arms.len() == 1 {
                    return None; // (nothing to fall back to)
                }
                let mut then = Region::default();
                self.bind(&mut then, v, vt, &arm.pat)?;
                let tv = self.arm_body(&mut then, v, vt, arm);
                self.env.truncate(mark);
                let tv = tv?;
                let mut els = Region::default();
                let ev = self.arms(&mut els, v, vt, &arms[1..], ty, e)?;
                if ty != Ty::Unit && (self.types[tv.0 as usize] != ty || self.types[ev.0 as usize] != ty) {
                    return None;
                }
                then.result = Some(tv);
                els.result = Some(ev);
                self.emit(r, ty, Op::If { cond: c, then, els }, e.span)
            }
        };
        Some(out)
    }

    /// An arm's body, its pattern's names bound. Where the arm takes apart
    /// a node the function took over and builds the same variant again
    /// ([`Lower::rebuilt`]), those builds write into the matched node.
    fn arm_body(&mut self, r: &mut Region, v: Val, vt: Ty, arm: &Arm) -> Option<Val> {
        let sites = self.rebuilt(v, vt, arm);
        let n = sites.len();
        self.rebuild.extend(sites);
        let x = self.expr(r, &arm.body);
        self.rebuild.truncate(self.rebuild.len() - n);
        x
    }

    /// `Bin(a, v, b) [if …] => … Bin(…) …` on a node the function took over
    /// (a parameter, owned): the builds of the variant the arm matched, as
    /// many fields, that give the arm's value in any of its branches (an
    /// `if`'s, a `match`'s inside it, a block's last expression: see
    /// [`crate::tail_exprs`]). Each is made an [`Op::With`] on the matched
    /// node with its variant ([`Lower::make_variant`]): the new fields
    /// written into it in place when it is held once (no node made, none
    /// freed; the fields written anew taken out of it first, so a child
    /// handed on is held once too), else on a copy. On each path through
    /// the arm one build at most, its last use of the node. The old path's
    /// `reuse_match`, in any branch.
    fn rebuilt(&self, v: Val, vt: Ty, arm: &Arm) -> Vec<(*const Expr, Val)> {
        if !self.taken.contains(&v) {
            return Vec::new();
        }
        let Pattern::Variant { path, args: pats, .. } = &arm.pat else { return Vec::new() };
        let Some((tid, vi, _)) = self.variant_pat(vt, path) else { return Vec::new() };
        if pats.is_empty() {
            return Vec::new();
        }
        let mut tails = Vec::new();
        crate::tail_exprs(&arm.body, &mut tails);
        tails
            .into_iter()
            .filter(|x| matches!(&x.kind, ExprKind::Call { callee, args } if args.len() == pats.len() && matches!(&callee.kind, ExprKind::Path(q) if matches!(self.p.lookup(self.module, q), Some(Resolved::Variant(t, w)) if (t, w) == (tid, vi)))))
            .map(|x| (x as *const Expr, v))
            .collect()
    }

    /// Whether `v` matches `arm`: its pattern's test, then its guard (if
    /// any) with the pattern's names bound, only where the pattern
    /// matched. None when it always matches.
    fn arm_test(&mut self, r: &mut Region, v: Val, vt: Ty, arm: &Arm) -> Option<Option<Val>> {
        let t = self.test(r, v, vt, &arm.pat)?;
        let Some(g) = &arm.guard else { return Some(t) };
        if self.ty(g)? != Ty::Bool {
            return None;
        }
        let mut gr = Region::default();
        let mark = self.env.len();
        let gv = self.bind(&mut gr, v, vt, &arm.pat).and_then(|_| self.expr(&mut gr, g));
        self.env.truncate(mark);
        let gv = gv?;
        // (the pattern's fields the guard does not read: not read here, so
        // the arm's body may take them out of the node it writes again,
        // `Bin(a, v, b) if k < v => Bin(add(a, k), v, b)`)
        let read = |x: Val, r: &Region| r.result == Some(x) || r.insts.iter().any(|j| j.op.operands().contains(&x) || j.op.regions().iter().any(|g| g.mentions(x)));
        let unread: Vec<Val> = gr.insts.iter().filter(|i| matches!(i.op, Op::Field { .. }) && !read(i.dst, &gr)).map(|i| i.dst).collect();
        gr.insts.retain(|i| !unread.contains(&i.dst));
        Some(Some(match t {
            None => {
                r.insts.append(&mut gr.insts);
                gv
            }
            Some(c) => {
                gr.result = Some(gv);
                let mut no = Region::default();
                let f = self.emit(&mut no, Ty::Bool, Op::Bool(false), g.span);
                no.result = Some(f);
                self.emit(r, Ty::Bool, Op::If { cond: c, then: gr, els: no }, g.span)
            }
        }))
    }

    /// Whether `v` matches `pat`: None when it always does, else a truth
    /// value computed here (no effects: parts and comparisons only).
    fn test(&mut self, r: &mut Region, v: Val, vt: Ty, pat: &Pattern) -> Option<Option<Val>> {
        let span = mimic_syntax::Span::default();
        Some(match pat {
            Pattern::Wild(_) | Pattern::Bind(..) => None,
            Pattern::As(inner, ..) => self.test(r, v, vt, inner)?,
            // a text: its length, then its bytes
            Pattern::Lit(Expr { kind: ExprKind::Str(t), .. }) if is_text(vt) => Some(self.emit(r, Ty::Bool, Op::TextIs(v, t.clone()), span)),
            // a text pattern with captures: matched as the runtime does
            Pattern::Route(parts, _) if is_text(vt) => Some(self.emit(r, Ty::Bool, Op::Route(v, parts.clone()), span)),
            Pattern::Lit(x) => {
                let k = self.literal(r, x, vt)?;
                Some(self.emit(r, Ty::Bool, Op::Bin(BinOp::Eq, v, k), span))
            }
            Pattern::Range { lo, hi, .. } => {
                if !matches!(vt, Ty::I64 | Ty::F64) {
                    return None;
                }
                let a = self.literal(r, lo, vt)?;
                let b = self.literal(r, hi, vt)?;
                let x = self.emit(r, Ty::Bool, Op::Bin(BinOp::Le, a, v), span);
                let y = self.emit(r, Ty::Bool, Op::Bin(BinOp::Lt, v, b), span);
                Some(self.emit(r, Ty::Bool, Op::Bin(BinOp::And, x, y), span))
            }
            Pattern::Or(alts, _) => {
                let mut names = Vec::new();
                pat.bound_names(&mut names);
                if !names.is_empty() {
                    return None;
                }
                let mut acc: Option<Val> = None;
                for a in alts {
                    let Some(t) = self.test(r, v, vt, a)? else { return Some(None) };
                    acc = Some(match acc {
                        None => t,
                        Some(c) => self.emit(r, Ty::Bool, Op::Bin(BinOp::Or, c, t), span),
                    });
                }
                acc
            }
            Pattern::Tuple(ps, _) if let Some(parts) = self.tuple_parts(v) => {
                if parts.len() != ps.len() {
                    return None;
                }
                let mut acc: Option<Val> = None;
                for ((x, pt), sub) in parts.into_iter().zip(ps) {
                    if let Some(t) = self.test(r, x, pt, sub)? {
                        acc = Some(match acc {
                            None => t,
                            Some(c) => self.emit(r, Ty::Bool, Op::Bin(BinOp::And, c, t), span),
                        });
                    }
                }
                acc
            }
            Pattern::Tuple(ps, _) => {
                let Ty::Agg(t @ mimic_check::types::Ty::Tup(_)) = vt else { return None };
                let parts = crate::parts(self.p, t)?;
                if parts.len() != ps.len() {
                    return None;
                }
                self.all_parts(r, v, &parts, ps.iter().enumerate().collect())?
            }
            // a variant of a union of the program's own: its tag, then the
            // tests of its fields (read only once the tag is known)
            Pattern::Variant { path, args, .. } => {
                let (tid, vi, inst) = self.variant_pat(vt, path)?;
                let tag = self.emit(r, Ty::I64, Op::Tag(v), span);
                let k = self.emit(r, Ty::I64, Op::Int(vi as i64), span);
                let c = self.emit(r, Ty::Bool, Op::Bin(BinOp::Eq, tag, k), span);
                if args.iter().all(|a| matches!(a, Pattern::Wild(_) | Pattern::Bind(..))) {
                    return Some(Some(c));
                }
                let mut then = Region::default();
                let mut acc: Option<Val> = None;
                for (k, sub) in args.iter().enumerate() {
                    if matches!(sub, Pattern::Wild(_) | Pattern::Bind(..)) {
                        continue;
                    }
                    let (x, ft) = self.variant_field(&mut then, v, tid, inst, vi, k)?;
                    let Some(t) = self.test(&mut then, x, ft, sub)? else { continue };
                    acc = Some(match acc {
                        None => t,
                        Some(a) => self.emit(&mut then, Ty::Bool, Op::Bin(BinOp::And, a, t), span),
                    });
                }
                let Some(a) = acc else { return Some(Some(c)) };
                then.result = Some(a);
                let mut els = Region::default();
                let no = self.emit(&mut els, Ty::Bool, Op::Bool(false), span);
                els.result = Some(no);
                Some(self.emit(r, Ty::Bool, Op::If { cond: c, then, els }, span))
            }
            Pattern::Record { path, fields, .. } => {
                let Ty::Agg(t @ mimic_check::types::Ty::Obj(id)) = vt else { return None };
                let tid = mimic_check::types::obj_tid(id);
                // the pattern names this very record type
                if self.p.lookup(self.module, path) != Some(Resolved::Type(tid)) {
                    return None;
                }
                let parts = crate::parts(self.p, t)?;
                let mut which = Vec::new();
                for (name, sub) in fields {
                    which.push((self.p.types[tid].field_index(name)?, sub));
                }
                self.all_parts(r, v, &parts, which)?
            }
            _ => return None,
        })
    }

    /// The parts `which` (index, pattern) of `v` all match: None if they
    /// always do.
    fn all_parts(&mut self, r: &mut Region, v: Val, parts: &[mimic_check::types::Ty], which: Vec<(usize, &Pattern)>) -> Option<Option<Val>> {
        let span = mimic_syntax::Span::default();
        let mut acc: Option<Val> = None;
        for (k, sub) in which {
            let pt = Ty::of(self.p, *parts.get(k)?)?;
            // (a part read only when its pattern tests something)
            let mut probe = Region::default();
            let tmp = Val(self.next);
            if self.test(&mut probe, tmp, pt, sub)?.is_none() && probe.insts.is_empty() {
                continue;
            }
            let x = self.emit(r, pt, Op::Get(v, k as u32), span);
            if let Some(t) = self.test(r, x, pt, sub)? {
                acc = Some(match acc {
                    None => t,
                    Some(c) => self.emit(r, Ty::Bool, Op::Bin(BinOp::And, c, t), span),
                });
            }
        }
        Some(acc)
    }

    /// Bind the names in `pat` (matched by `v`) for the arm's body: each to
    /// its part, of the type the checker gave the name.
    fn bind(&mut self, r: &mut Region, v: Val, vt: Ty, pat: &Pattern) -> Option<()> {
        let span = mimic_syntax::Span::default();
        match pat {
            Pattern::Wild(_) | Pattern::Lit(_) | Pattern::Range { .. } | Pattern::Or(..) => {}
            Pattern::Bind(name, _) => {
                if self.tuple_parts(v).is_some() || self.spec.binds.get(&id(pat)).and_then(|t| Ty::of(self.p, *t)) != Some(vt) {
                    return None;
                }
                self.env.push((name.clone(), v, vt));
            }
            Pattern::As(inner, name, _) => {
                if self.tuple_parts(v).is_some() {
                    return None;
                }
                self.bind(r, v, vt, inner)?;
                self.env.push((name.clone(), v, vt));
            }
            Pattern::Tuple(ps, _) if let Some(parts) = self.tuple_parts(v) => {
                for ((x, pt), sub) in parts.into_iter().zip(ps) {
                    self.bind(r, x, pt, sub)?;
                }
            }
            Pattern::Tuple(ps, _) => {
                let Ty::Agg(t) = vt else { return None };
                let parts = crate::parts(self.p, t)?;
                for (k, sub) in ps.iter().enumerate() {
                    let mut names = Vec::new();
                    sub.bound_names(&mut names);
                    if names.is_empty() {
                        continue;
                    }
                    let pt = Ty::of(self.p, *parts.get(k)?)?;
                    let x = self.emit(r, pt, Op::Get(v, k as u32), span);
                    self.bind(r, x, pt, sub)?;
                }
            }
            // (the value known to be of this variant: its fields read)
            Pattern::Variant { path, args, .. } => {
                let (tid, vi, inst) = self.variant_pat(vt, path)?;
                for (k, sub) in args.iter().enumerate() {
                    let mut names = Vec::new();
                    sub.bound_names(&mut names);
                    if names.is_empty() {
                        continue;
                    }
                    let (x, ft) = self.variant_field(r, v, tid, inst, vi, k)?;
                    self.bind(r, x, ft, sub)?;
                }
            }
            // (the text known to match: each capture taken from it)
            Pattern::Route(parts, _) => {
                if !is_text(vt) {
                    return None;
                }
                // (found once, each capture then read where it is)
                let at = self.emit(r, Ty::I64, Op::RouteSpans(v, parts.clone()), span);
                let mut k = 0;
                for part in parts {
                    let mimic_syntax::ast::RoutePart::Capture { name, .. } = part else { continue };
                    let ct = Ty::of(self.p, *self.spec.route_binds.get(&(id(pat), k))?)?;
                    let x = self.emit(r, ct, Op::RouteCap(v, at, k as u32), span);
                    self.env.push((name.clone(), x, ct));
                    k += 1;
                }
            }
            Pattern::Record { fields, .. } => {
                let Ty::Agg(t @ mimic_check::types::Ty::Obj(id)) = vt else { return None };
                let tid = mimic_check::types::obj_tid(id);
                let parts = crate::parts(self.p, t)?;
                for (name, sub) in fields {
                    let mut names = Vec::new();
                    sub.bound_names(&mut names);
                    if names.is_empty() {
                        continue;
                    }
                    let k = self.p.types[tid].field_index(name)?;
                    let pt = Ty::of(self.p, *parts.get(k)?)?;
                    let x = self.emit(r, pt, Op::Get(v, k as u32), span);
                    self.bind(r, x, pt, sub)?;
                }
            }
            _ => return None,
        }
        Some(())
    }

    /// A literal of a pattern (a number, maybe negated, or a truth value)
    /// as a value of type `t`.
    fn literal(&mut self, r: &mut Region, x: &Expr, t: Ty) -> Option<Val> {
        let span = x.span;
        let (neg, inner) = match &x.kind {
            ExprKind::Unary { op: UnOp::Neg, expr } => (true, &**expr),
            _ => (false, x),
        };
        let op = match (&inner.kind, t) {
            (ExprKind::Int(n), Ty::I64) => Op::Int(if neg { n.checked_neg()? } else { *n }),
            (ExprKind::Int(n), Ty::F64) => Op::Float(if neg { -(*n as f64) } else { *n as f64 }),
            (ExprKind::Float(f), Ty::F64) => Op::Float(if neg { -f } else { *f }),
            (ExprKind::Bool(b), Ty::Bool) if !neg => Op::Bool(*b),
            _ => return None,
        };
        Some(self.emit(r, t, op, span))
    }

    /// A one-parameter lambda's body as a region, its parameter bound to `v`.
    /// Whether `t` is a union of the program's own on the heap.
    fn own_union_ty(&self, t: Ty) -> bool {
        matches!(t, Ty::Rec(c @ mimic_check::types::Ty::Obj(_)) if crate::own_union(self.p, c))
    }

    /// The union (its type id) and variant a pattern's path names, for a
    /// value of type `vt` (a union of the program's own), and the value's
    /// own type (a generic one's arguments in it).
    fn variant_pat(&self, vt: Ty, path: &[String]) -> Option<(usize, usize, mimic_check::types::Ty)> {
        let Ty::Rec(inst @ mimic_check::types::Ty::Obj(id)) = vt else { return None };
        if !self.own_union_ty(vt) {
            return None;
        }
        match self.p.lookup(self.module, path) {
            Some(Resolved::Variant(t, vi)) if t == mimic_check::types::obj_tid(id) => Some((t, vi, inst)),
            _ => None,
        }
    }

    /// The type of field `k` of variant `vi` of the union `tid`, a value of
    /// type `inst` (one the IR has).
    fn variant_field_ty(&self, tid: usize, inst: mimic_check::types::Ty, vi: usize, k: usize) -> Option<Ty> {
        let f = self.p.types[tid].variants().get(vi)?.fields.get(k)?;
        Ty::of(self.p, mimic_check::types::field_type(self.p, tid, inst, f))
    }

    /// Field `k` of variant `vi` of the union `tid`, read from `v` (of that
    /// variant, of type `inst`), and its type.
    fn variant_field(&mut self, r: &mut Region, v: Val, tid: usize, inst: mimic_check::types::Ty, vi: usize, k: usize) -> Option<(Val, Ty)> {
        let ft = self.variant_field_ty(tid, inst, vi, k)?;
        let x = self.emit(r, ft, Op::Field { base: v, tid, var: Some(vi as u32), k: k as u32, borrow: false, take: false }, mimic_syntax::Span::default());
        Some((x, ft))
    }

    /// The union and variant `callee` names (a path, not a variable), for a
    /// value of type `ty`.
    fn variant_named(&self, callee: &Expr, ty: Ty) -> Option<(usize, usize, mimic_check::types::Ty)> {
        let ExprKind::Path(path) = &callee.kind else { return None };
        if path.len() == 1 && self.env.iter().any(|(n, ..)| *n == path[0]) {
            return None;
        }
        self.variant_pat(ty, path)
    }

    /// `Push(x)`, `Add`: a variant of a union of the program's own made on
    /// the heap, each value of the type its field has.
    fn make_variant(&mut self, r: &mut Region, e: &Expr, (tid, vi, inst): (usize, usize, mimic_check::types::Ty), args: &[Expr], ty: Ty) -> Option<Val> {
        if self.p.types[tid].variants().get(vi)?.fields.len() != args.len() {
            return None;
        }
        let mut fields = Vec::new();
        for (k, x) in args.iter().enumerate() {
            let ft = self.variant_field_ty(tid, inst, vi, k)?;
            // (`[Attr[_]]` for `[Attr[M]]`, or the other way: an instance
            // of the same union, its type arguments not all known on one
            // side, laid out the same, its fields of them boxed)
            // (one of a type known only when running, `push(attrs,
            // Prop(…))` onto a `[Attr[_]]`: left to the old path, which
            // converts it to the field's type)
            let xt = self.ty(x)?;
            if matches!(x.kind, ExprKind::Named { .. }) {
                return None;
            }
            fields.push(if xt == ft || unions_alike(xt, ft) {
                self.expr(r, x)?
            } else if looser(xt, ft) {
                self.embed_as(r, x, ft)?
            } else {
                return None;
            });
        }
        let moves = vec![false; fields.len()];
        // (a build of the variant a `match` arm matched on a node the
        // function took over: written into that node, see `rebuilt`)
        if let Some(&(_, base)) = self.rebuild.iter().rev().find(|s| std::ptr::eq(s.0, e))
            && self.types[base.0 as usize] == ty
        {
            let fields = fields.into_iter().enumerate().map(|(k, x)| (k as u32, x)).collect();
            return Some(self.emit(r, ty, Op::With { base, tid, var: Some(vi as u32), fields, moved: false, moves, changes: Vec::new() }, e.span));
        }
        Some(self.emit(r, ty, Op::Record { tid, var: Some(vi as u32), fields, moves }, e.span))
    }

    /// The loop state kept as parts that `name` reads here (see
    /// [`Lower::parts_loop`]), unless a name bound since hides it.
    fn virt_named(&self, name: &str) -> Option<usize> {
        let k = self.virt.iter().rposition(|v| v.name == name)?;
        (!self.env.get(self.virt[k].mark..)?.iter().any(|(n, ..)| n == name)).then_some(k)
    }

    fn virt_of(&self, e: &Expr) -> Option<usize> {
        match &e.kind {
            ExprKind::Path(p) if p.len() == 1 => self.virt_named(&p[0]),
            _ => None,
        }
    }

    /// Part `k` of the loop state `v` (a [`Virt`]): the value taken in the
    /// step, read in place in `done`.
    fn virt_part(&mut self, r: &mut Region, v: usize, k: usize, span: mimic_syntax::Span) -> Option<Val> {
        let t = *self.virt[v].tys.get(k)?;
        Some(match &self.virt[v].parts {
            Some(ps) => ps[k],
            None => {
                let var = self.virt[v].var;
                self.emit(r, t, Op::Get(var, k as u32), span)
            }
        })
    }

    /// `x ▷ settle(s => …, s => …)` (or `evolve`) over a tuple on the heap
    /// (`(0, ⍬)`): the state kept as its parts from step to step, as the
    /// variables of a `while` loop are, no tuple made for each step. The
    /// lambdas' state read only as its parts (`let (i, acc) = s`, `s.0`;
    /// the whole of it, in the step, is a tuple made of them); each step's
    /// tuple written out becomes the parts of the next state. The loop
    /// gives a tuple again. None when it does not apply (nothing kept).
    fn parts_loop(&mut self, r: &mut Region, e: &Expr, args: &[Expr], evolve: bool, ty: Ty) -> Option<Val> {
        let Ty::Rec(tt @ mimic_check::types::Ty::Tup(_)) = ty else { return None };
        let tys = crate::heap_tuple(self.p, tt)?;
        let n = tys.len();
        let (step, done) = if evolve { (&args[2], None) } else { (&args[1], Some(&args[2])) };
        let ExprKind::Lambda { params: sp, body: sbody } = &step.kind else { return None };
        let init = self.expr(r, &args[0])?;
        let init = self.as_parts(r, init, tt, &tys, e.span)?;
        let count = if evolve {
            if self.ty(&args[1])? != Ty::I64 {
                return None;
            }
            Some(self.expr(r, &args[1])?)
        } else {
            None
        };
        let pt = Ty::Parts(tt);
        let var = Val(self.next);
        self.next += 1;
        self.types.push(pt);
        let done = match done {
            Some(d) => {
                let ExprKind::Lambda { params, body } = &d.kind else { return None };
                let mut reg = Region::default();
                self.virt.push(Virt { name: params[0].clone(), mark: self.env.len(), var, tt, tys: tys.clone(), parts: None });
                let out = self.expr(&mut reg, body);
                self.virt.pop();
                reg.result = Some(out?);
                Some(reg)
            }
            None => None,
        };
        let mut reg = Region::default();
        let parts: Vec<Val> = tys.iter().enumerate().map(|(k, t)| self.emit(&mut reg, *t, Op::Part(var, k as u32), e.span)).collect();
        self.virt.push(Virt { name: sp[0].clone(), mark: self.env.len(), var, tt, tys: tys.clone(), parts: Some(parts) });
        // (a step calling a function, `s => step(s, …)`: its body lowered
        // here, as a step's is, the parameter reading the state's parts)
        let inlined = if crate::inline_steps() && matches!(sbody.kind, ExprKind::Call { .. }) {
            self.in_step += 1;
            let v = self.inline_call(&mut reg, sbody);
            self.in_step -= 1;
            v
        } else {
            None
        };
        let out = inlined.or_else(|| self.expr(&mut reg, sbody));
        self.virt.pop();
        let out = out?;
        if self.types[out.0 as usize] != ty {
            return None;
        }
        let next = self.as_parts(&mut reg, out, tt, &tys, e.span)?;
        reg.result = Some(next);
        let lp = self.emit(r, pt, Op::Loop { init, var, count, index: None, done, step: reg, moved: false, extra: Vec::new() }, e.span);
        // the last state a tuple again (every part taken)
        let fields: Vec<Val> = tys.iter().enumerate().map(|(k, t)| self.emit(r, *t, Op::Part(lp, k as u32), e.span)).collect();
        Some(self.emit(r, ty, Op::Record { tid: usize::MAX, var: None, moves: vec![false; n], fields }, e.span))
    }

    /// `v`, a tuple on the heap made in `r` (of type `tt`, parts `tys`), as
    /// its parts ([`Ty::Parts`]): a tuple written out (in each branch of an
    /// `if`) packs its parts instead, no tuple made; any other is read
    /// part by part.
    fn as_parts(&mut self, r: &mut Region, v: Val, tt: mimic_check::types::Ty, tys: &[Ty], span: mimic_syntax::Span) -> Option<Val> {
        let pt = Ty::Parts(tt);
        let used = r.insts.iter().any(|i| i.op.operands().contains(&v) || i.op.regions().iter().any(|g| g.mentions(v)));
        if !used && let Some(j) = r.insts.iter().rposition(|i| i.dst == v) {
            match &mut r.insts[j].op {
                Op::Record { tid: usize::MAX, var: None, fields, moves } if fields.len() == tys.len() => {
                    let (parts, moves) = (std::mem::take(fields), std::mem::take(moves));
                    r.insts[j].op = Op::Pack { parts, moves };
                    r.insts[j].ty = pt;
                    self.types[v.0 as usize] = pt;
                    return Some(v);
                }
                Op::If { then, els, .. } => {
                    let (mut then, mut els) = (std::mem::take(then), std::mem::take(els));
                    let (tv, ev) = (then.result?, els.result?);
                    let tv = self.as_parts(&mut then, tv, tt, tys, span);
                    let ev = self.as_parts(&mut els, ev, tt, tys, span);
                    then.result = tv;
                    els.result = ev;
                    let Op::If { then: t0, els: e0, .. } = &mut r.insts[j].op else { return None };
                    (*t0, *e0) = (then, els);
                    tv?;
                    ev?;
                    r.insts[j].ty = pt;
                    self.types[v.0 as usize] = pt;
                    return Some(v);
                }
                _ => {}
            }
        }
        let parts: Vec<Val> = tys.iter().enumerate().map(|(k, t)| self.emit(r, *t, Op::Field { base: v, tid: usize::MAX, var: None, k: k as u32, borrow: false, take: false }, span)).collect();
        let moves = vec![false; parts.len()];
        Some(self.emit(r, pt, Op::Pack { parts, moves }, span))
    }

    fn lambda_region(&mut self, e: &Expr, v: Val, t: Ty) -> Option<Region> {
        let ExprKind::Lambda { params, body } = &e.kind else { return None };
        let mut reg = Region::default();
        self.env.push((params[0].clone(), v, t));
        let out = self.expr(&mut reg, body);
        self.env.pop();
        reg.result = Some(out?);
        Some(reg)
    }

    /// A loop's step lambda as a region, as [`Self::lambda_region`], but a
    /// body that is a call of a user function (`s => step(s, px)`) has
    /// that function's body lowered in place: its state is then the loop's
    /// own value in the step, which later passes can keep in registers
    /// (a record's fields, a list's length) across steps.
    fn step_region(&mut self, e: &Expr, v: Val, t: Ty) -> Option<Region> {
        let ExprKind::Lambda { params, body } = &e.kind else { return None };
        if !crate::inline_steps() {
            return self.lambda_region(e, v, t);
        }
        self.in_step += 1;
        let mut reg = Region::default();
        self.env.push((params[0].clone(), v, t));
        let out = self.inline_call(&mut reg, body);
        self.env.pop();
        let out = match out {
            Some(out) => {
                reg.result = Some(out);
                Some(reg)
            }
            None => self.lambda_region(e, v, t),
        };
        self.in_step -= 1;
        out
    }

    /// The body of the user function `e` calls, lowered here, its
    /// parameters the arguments (each evaluated once, as the call would):
    /// its calls and embeddings compiled with its own types (an entry of
    /// [`Function::inlined`]). Nothing is emitted when it is not covered.
    fn inline_call(&mut self, r: &mut Region, e: &Expr) -> Option<Val> {
        let ExprKind::Call { callee, args } = &e.kind else { return None };
        let ExprKind::Path(path) = &callee.kind else { return None };
        if path.len() == 1 && self.env.iter().any(|(n, ..)| *n == path[0]) {
            return None;
        }
        let Some(Resolved::Fn(f)) = self.p.lookup(self.module, path) else { return None };
        let FnKind::User(d) = &self.p.fns[f].kind else { return None };
        // the function being lowered as a loop calling itself (last): the
        // next state, its record with the call's other arguments as the
        // numbers it carries
        if let Some((tf, n, _, _, shape)) = self.tail_self.last().cloned()
            && tf == f
            && self.inside.last() == Some(&f)
            && d.params.len() == args.len()
        {
            let key = self.spec.calls.get(&id(e))?.clone();
            let cs = self.hints.spec(&key)?;
            if !std::rc::Rc::ptr_eq(&cs, &self.spec) && *cs != *self.spec {
                return None;
            }
            let Ty::Rec(rt) = self.ty(&args[shape.state])? else { return None };
            let tid = tail_tid(rt)?;
            let base = self.expr(r, &args[shape.state])?;
            let mut fields = vec![(n, self.emit(r, Ty::Bool, Op::Bool(false), e.span))];
            for (j, k) in shape.carried.iter().enumerate() {
                fields.push((n + 1 + j as u32, self.expr(r, &args[*k])?));
            }
            let moves = vec![false; fields.len()];
            let next = self.emit(r, Ty::Rec(rt), Op::With { base, tid, var: None, fields, moved: false, moves, changes: Vec::new() }, e.span);
            self.tail_self.last_mut()?.3.push(next);
            return Some(next);
        }
        if f == self.fid || self.inside.contains(&f) || d.params.len() != args.len() || self.inline_depth > 0 || returns(&d.body) {
            return None;
        }
        let key = self.spec.calls.get(&id(e))?.clone();
        let cs = self.hints.spec(&key)?;
        if runs_apart(self.hints, &d.body) {
            return None;
        }
        let ret = Ty::of(self.p, cs.ret)?;
        let (mark, env_mark, n_inl) = (r.insts.len(), self.env.len(), self.inlined.len());
        let undo = |l: &mut Self, r: &mut Region| {
            r.insts.truncate(mark);
            l.env.truncate(env_mark);
            l.inlined.truncate(n_inl);
        };
        let mut binds = Vec::new();
        // (a loop's state kept as its parts, handed on whole: the
        // parameter reads the same parts)
        let mut virts: Vec<Virt> = Vec::new();
        // (each argument of an IR type: else nothing is emitted)
        if args.iter().any(|a| self.ty(a).is_none()) {
            return None;
        }
        // (a view of bytes handed to a parameter taking one: the body
        // reads it as a view too, nothing made)
        let views = if self.in_step == 0 { self.call_views(e, ret) } else { Vec::new() };
        let mut inner_views: Vec<View> = Vec::new();
        for (k, (prm, a)) in d.params.iter().zip(args).enumerate() {
            let t = self.ty(a)?;
            // the callee specialised on exactly these types
            if Ty::of(self.p, *cs.params.get(k)?) != Some(t) {
                undo(self, r);
                return None;
            }
            if let Some(v) = self.virt_of(a)
                && self.virt[v].parts.is_some()
            {
                let o = &self.virt[v];
                virts.push(Virt { name: prm.name.clone(), mark: 0, var: o.var, tt: o.tt, tys: o.tys.clone(), parts: o.parts.clone() });
                continue;
            }
            if views.get(k).copied().unwrap_or(false) && !self.deny.contains(&(a as *const Expr as usize)) {
                let Some((b, off, len)) = self.view_parts(r, a) else {
                    undo(self, r);
                    return None;
                };
                let bt = self.types[b.0 as usize];
                let n = self.views.len() + inner_views.len();
                binds.push((view_marker(n), b, bt));
                inner_views.push(View { name: prm.name.clone(), base: b, off, len, el: view_el(bt), marker: binds.len() - 1, key: a as *const Expr as usize });
                continue;
            }
            let Some(x) = self.expr(r, a) else {
                undo(self, r);
                return None;
            };
            binds.push((prm.name.clone(), x, t));
        }
        self.views.extend(inner_views);
        // a function calling itself last (a heap's sift), its record first
        // and given back: lowered as a loop over the record, the other
        // parameters carried as numbers (Op::Loop's `extra`)
        let tail = if self.tail_loops && self.in_step > 0 && virts.is_empty() { self.tail_loop_shape(f, d, &binds, ret) } else { None };
        let mut names: Vec<String> = d.params.iter().map(|q| q.name.clone()).collect();
        d.body.bound_names(&mut names);
        if let Some(shape) = tail {
            return self.tail_loop(r, e, f, cs, binds, names, shape, ret, undo_marks(mark, env_mark, n_inl), false);
        }
        self.inlined.push((f, cs.clone()));
        let ctx = self.inlined.len() as u32;
        let saved = (
            std::mem::replace(&mut self.spec, cs),
            std::mem::replace(&mut self.module, self.p.fns[f].module),
            std::mem::replace(&mut self.env, binds),
            std::mem::replace(&mut self.local_names, names),
            std::mem::take(&mut self.lazies),
            std::mem::replace(&mut self.bail, false),
            std::mem::replace(&mut self.ctx, ctx),
            self.miss.take(),
        );
        // (the caller's loop states are not the callee's names)
        let outer_virt = std::mem::replace(&mut self.virt, virts);
        for v in self.virt.iter_mut() {
            v.mark = self.env.len();
        }
        self.inside.push(f);
        // (a `return` in the body leaves the callee, not this function)
        let tops = (std::mem::replace(&mut self.top, false), std::mem::replace(&mut self.tail_top, std::ptr::null()));
        // (what lowering asks the code generator about the body, it asks
        // with the body's own types, as where the function is compiled on
        // its own: a `¨` there fused, not embedded, in a loop's step too.
        // Its map then writes the next row into the one the step lets go,
        // as the embedding did: over the row itself when it reads it at
        // its own index only, else into the loop's spare; the ranges of
        // the numbers it reads carried over, so its index checks are
        // proven or hoisted as before (`knapsack`'s row))
        self.hints.enter(Some((f, self.spec.clone())));
        let body_mark = r.insts.len();
        let out = self.block(r, &d.body);
        self.hints.enter(None);
        self.body_at = body_mark;
        (self.top, self.tail_top) = tops;
        self.virt = outer_virt;
        self.inside.pop();
        let bailed = self.bail;
        let (spec, module, env, names, lazies, bail, ctx, miss) = saved;
        (self.spec, self.module, self.local_names, self.lazies, self.bail, self.ctx, self.miss) = (spec, module, names, lazies, bail, ctx, miss);
        self.env = env;
        let out = match out {
            Some(v) if !bailed && self.types[v.0 as usize] == ret => v,
            _ => {
                undo(self, r);
                return None;
            }
        };
        // (debug information: what the body computes is at the call, the
        // callee's places being in its own file)
        fn at(r: &mut Region, span: mimic_syntax::Span) {
            for i in &mut r.insts {
                i.span = span;
                match &mut i.op {
                    Op::If { then, els, .. } => {
                        at(then, span);
                        at(els, span);
                    }
                    Op::Loop { done, step, .. } => {
                        if let Some(d) = done {
                            at(d, span);
                        }
                        at(step, span);
                    }
                    _ => {}
                }
            }
        }
        let mut body = Region { insts: r.insts.split_off(body_mark), result: None };
        at(&mut body, e.span);
        r.insts.append(&mut body.insts);
        Some(out)
    }
}

/// How a function calling itself last is a loop: the parameter that is its
/// record (the state), the numbers it carries (fields after the record's own
/// and its flag, in this order), and the parameters every call of itself
/// hands on as they are (read from outside the loop: a list, `img`).
#[derive(Clone, Debug, Default)]
struct TailShape {
    state: usize,
    carried: Vec<usize>,
    same: Vec<usize>,
}

/// The record type a loop made of a function calling itself steps.
fn tail_tid(t: mimic_check::types::Ty) -> Option<usize> {
    match t {
        mimic_check::types::Ty::Obj(id) => Some(mimic_check::types::obj_tid(id)),
        _ => None,
    }
}

/// The most expressions a function's body may have to be lowered in place
/// at a call ([`Lower::worth_inlining`]), and the most bodies lowered in
/// place in one function (code size and compile time stay bounded).
const INLINE_SIZE: usize = 64;
const INLINE_MAX: usize = 16;

/// Where to cut back to when an inlining gives up.
#[derive(Clone, Copy)]
struct Marks {
    insts: usize,
    env: usize,
    inlined: usize,
}

fn undo_marks(insts: usize, env: usize, inlined: usize) -> Marks {
    Marks { insts, env, inlined }
}

impl Lower<'_> {
    /// Whether `f` (declared `d`, its arguments `binds`) is a function
    /// calling itself only last, its first parameter a record of the type
    /// it returns and the others numbers, whose record can stay in
    /// registers: that record's type and own field count.
    fn tail_loop_shape(&mut self, f: FnId, d: &mimic_syntax::ast::FnDecl, binds: &[(String, Val, Ty)], ret: Ty) -> Option<(usize, u32, TailShape)> {
        // the record: the one parameter of the type it returns
        let Ty::Rec(rt) = ret else { return None };
        let states: Vec<usize> = (0..binds.len()).filter(|k| binds[*k].2 == ret).collect();
        let [state] = states[..] else { return None };
        // the others: numbers carried, or (any other value) handed on as
        // they are by every call of itself, their names never bound again
        let mut bound = Vec::new();
        d.body.bound_names(&mut bound);
        let m0 = self.p.fns[f].module;
        let mut self_calls: Vec<Vec<Expr>> = Vec::new();
        d.body.walk(&mut |x| {
            if let ExprKind::Call { callee, args } = &x.kind
                && matches!(&callee.kind, ExprKind::Path(p) if matches!(self.p.lookup(m0, p), Some(Resolved::Fn(g)) if g == f))
            {
                self_calls.push(args.clone());
            }
        });
        let mut shape = TailShape { state, ..Default::default() };
        for (k, (name, _, t)) in binds.iter().enumerate() {
            if k == state {
                continue;
            }
            if matches!(t, Ty::I64 | Ty::F64 | Ty::Bool | Ty::Int(_) | Ty::F32 | Ty::Cplx(_)) {
                shape.carried.push(k);
            } else if !bound.contains(name)
                && self_calls.iter().all(|a| matches!(a.get(k).map(|x| &x.kind), Some(ExprKind::Path(q)) if q.len() == 1 && q[0] == *name))
            {
                shape.same.push(k);
            } else {
                return None;
            }
        }
        let tid = tail_tid(rt)?;
        let mimic_syntax::ast::TypeKind::Record(fs) = &self.p.types[tid].decl.kind else { return None };
        let n = fs.len() as u32;
        let m = self.p.fns[f].module;
        let calls_f = |x: &Expr| matches!(&x.kind, ExprKind::Call { callee, .. } if matches!(&callee.kind, ExprKind::Path(p) if matches!(self.p.lookup(m, p), Some(Resolved::Fn(g)) if g == f)));
        let mut all = 0usize;
        d.body.walk(&mut |x| {
            if calls_f(x) {
                all += 1;
            }
        });
        // (in last position: a block's value, an `if`'s branches)
        fn last(e: &Expr, calls_f: &dyn Fn(&Expr) -> bool) -> usize {
            match &e.kind {
                _ if calls_f(e) => 1,
                ExprKind::If { then, els, .. } => last_b(then, calls_f) + els.as_deref().map_or(0, |x| last(x, calls_f)),
                ExprKind::Block(b) => last_b(b, calls_f),
                _ => 0,
            }
        }
        fn last_b(b: &Block, calls_f: &dyn Fn(&Expr) -> bool) -> usize {
            b.tail.as_deref().map_or(0, |t| last(t, calls_f))
        }
        // its arguments must not call it again
        let tails = last_b(&d.body, &calls_f);
        if all == 0 || tails != all {
            return None;
        }
        self.hints.reg_record(tid).then_some((tid, n, shape))
    }

    /// `f`'s body lowered as a loop (see [`Lower::tail_loop_shape`]): its
    /// record the loop's state, its other parameters fields `n + 1, …` of
    /// it and field `n` set where it returns; a call of itself last the next
    /// state ([`Lower::inline_call`]), anything else it gives the last.
    #[allow(clippy::too_many_arguments)]
    fn tail_loop(&mut self, r: &mut Region, e: &Expr, f: FnId, cs: std::rc::Rc<Spec>, binds: Vec<(String, Val, Ty)>, names: Vec<String>, (tid, n, shape): (usize, u32, TailShape), ret: Ty, marks: Marks, own: bool) -> Option<Val> {
        let FnKind::User(d) = &self.p.fns[f].kind else { return None };
        let span = e.span;
        let init = binds[shape.state].1;
        let mut extra = vec![self.emit(r, Ty::Bool, Op::Bool(false), span)];
        extra.extend(shape.carried.iter().map(|k| binds[*k].1));
        let var = Val(self.next);
        self.next += 1;
        self.types.push(ret);
        let mut done = Region::default();
        let flag = self.emit(&mut done, Ty::Bool, Op::Field { base: var, tid, var: None, k: n, borrow: true, take: false }, span);
        done.result = Some(flag);
        let mut step = Region::default();
        let mut env = vec![(binds[shape.state].0.clone(), var, ret)];
        for (j, k) in shape.carried.iter().enumerate() {
            let (name, _, t) = &binds[*k];
            let x = self.emit(&mut step, *t, Op::Field { base: var, tid, var: None, k: n + 1 + j as u32, borrow: true, take: false }, span);
            env.push((name.clone(), x, *t));
        }
        // (handed on as they are: the values from outside the loop)
        for k in &shape.same {
            env.push(binds[*k].clone());
        }
        // (the function's own body: its own context, nothing inlined)
        if !own {
            self.inlined.push((f, cs.clone()));
        }
        let ctx = if own { self.ctx } else { self.inlined.len() as u32 };
        let saved = (
            std::mem::replace(&mut self.spec, cs),
            std::mem::replace(&mut self.module, self.p.fns[f].module),
            std::mem::replace(&mut self.env, env),
            std::mem::replace(&mut self.local_names, names),
            std::mem::take(&mut self.lazies),
            std::mem::replace(&mut self.bail, false),
            std::mem::replace(&mut self.ctx, ctx),
            self.miss.take(),
        );
        self.inside.push(f);
        self.tail_self.push((f, n, tid, Vec::new(), shape));
        let out = self.block(&mut step, &d.body);
        let (_, _, _, nexts, _) = self.tail_self.pop()?;
        self.inside.pop();
        let bailed = self.bail;
        let (spec, module, env, names, lazies, bail, ctx, miss) = saved;
        (self.spec, self.module, self.local_names, self.lazies, self.bail, self.ctx, self.miss) = (spec, module, names, lazies, bail, ctx, miss);
        self.env = env;
        let give_up = |l: &mut Self, r: &mut Region| {
            r.insts.truncate(marks.insts);
            l.env.truncate(marks.env);
            l.inlined.truncate(marks.inlined);
            None
        };
        let out = match out {
            Some(v) if !bailed && self.types[v.0 as usize] == ret => v,
            _ => return give_up(self, r),
        };
        step.result = Some(out);
        // each value given last that is not a next state: the last one
        // (field n set)
        fn finish(l: &mut Lower, g: &mut Region, nexts: &[Val], tid: usize, n: u32, ret: Ty, span: mimic_syntax::Span) {
            let Some(v) = g.result else { return };
            if nexts.contains(&v) {
                return;
            }
            if let Some(i) = g.insts.iter_mut().rev().find(|i| i.dst == v)
                && let Op::If { then, els, .. } = &mut i.op
            {
                let (mut a, mut b) = (std::mem::take(then), std::mem::take(els));
                finish(l, &mut a, nexts, tid, n, ret, span);
                finish(l, &mut b, nexts, tid, n, ret, span);
                if let Some(i) = g.insts.iter_mut().rev().find(|i| i.dst == v)
                    && let Op::If { then, els, .. } = &mut i.op
                {
                    (*then, *els) = (a, b);
                }
                return;
            }
            let t = l.emit(g, Ty::Bool, Op::Bool(true), span);
            let w = l.emit(g, ret, Op::With { base: v, tid, var: None, fields: vec![(n, t)], moved: false, moves: vec![false], changes: Vec::new() }, span);
            g.result = Some(w);
        }
        finish(self, &mut step, &nexts, tid, n, ret, span);
        // a next state used anywhere but as what a branch gives: not a
        // call last after all
        fn used(g: &Region, nexts: &[Val]) -> bool {
            g.insts.iter().any(|i| i.op.operands().iter().any(|v| nexts.contains(v)) || i.op.regions().iter().any(|h| used(h, nexts)))
        }
        if used(&step, &nexts) || used(&done, &nexts) {
            return give_up(self, r);
        }
        let _ = d;
        Some(self.emit(r, ret, Op::Loop { init, var, count: None, index: None, done: Some(done), step, moved: false, extra }, span))
    }
}

/// A single number or truth value (not a value with parts).
fn scalar(t: Ty) -> bool {
    matches!(t, Ty::I64 | Ty::F64 | Ty::Bool | Ty::Int(_) | Ty::F32 | Ty::Cplx(_))
}

impl Lower<'_> {
    fn emit(&mut self, r: &mut Region, ty: Ty, op: Op, span: mimic_syntax::Span) -> Val {
        let dst = Val(self.next);
        self.next += 1;
        self.types.push(ty);
        r.insts.push(Inst { dst, ty, op, span });
        dst
    }

    /// The IR type of an expression, from the checker.
    fn ty(&self, e: &Expr) -> Option<Ty> {
        let t = Ty::of(self.p, *self.spec.exprs.get(&id(e))?)?;
        // (`[]` alone says nothing of its elements: no type of its own, the
        // list wanted where it stands made, `next: []` in a `with`)
        if matches!(&e.kind, ExprKind::Array(xs) if xs.is_empty()) && t == Ty::Rec(mimic_check::types::Ty::Arr(mimic_check::types::El::Dyn, 0)) {
            return None;
        }
        Some(t)
    }

    /// Whether `name` is read in an `unsafe` block or given to a C
    /// function in these statements or the tail: C may write into it.
    fn lent_to_c(&self, name: &str, stmts: &[Stmt], tail: Option<&Expr>) -> bool {
        let found = std::cell::Cell::new(false);
        let named = |y: &Expr| matches!(&y.kind, ExprKind::Path(p) if p.len() == 1 && p[0] == name);
        let mut look = |x: &Expr| match &x.kind {
            ExprKind::Unsafe(b) => b.walk(&mut |y| {
                if named(y) {
                    found.set(true);
                }
            }),
            ExprKind::Call { callee, args } if matches!(&callee.kind, ExprKind::Path(p) if matches!(self.p.lookup(self.module, p), Some(Resolved::Fn(f)) if matches!(self.p.fns[f].kind, FnKind::Extern { .. }) && self.p.mods[self.p.fns[f].module].name != "prelude")) => {
                for a in args {
                    a.walk(&mut |y| {
                        if named(y) {
                            found.set(true);
                        }
                    });
                }
            }
            _ => {}
        };
        let b = Block { stmts: stmts.to_vec(), tail: tail.map(|t| Box::new(t.clone())), span: Default::default() };
        b.walk(&mut look);
        found.get()
    }

    fn block(&mut self, r: &mut Region, b: &Block) -> Option<Val> {
        self.stmts(r, &b.stmts, b.tail.as_deref(), b.span)
    }

    /// Statements then a tail (a block, or what follows a statement in
    /// one).
    fn stmts(&mut self, r: &mut Region, stmts: &[Stmt], tail: Option<&Expr>, span: mimic_syntax::Span) -> Option<Val> {
        let floor = self.env.len();
        self.stmts_in(r, stmts, tail, span, floor, false)
    }

    /// [`Self::stmts`], where an assignment may rebind any variable bound
    /// at `floor` or later in `env` (those of the block, and of enclosing
    /// blocks whose bindings the caller carries on: a loop's state, a
    /// branch's changes); `keep`: the block's bindings are left in `env`
    /// for the caller to read (and truncate).
    fn stmts_in(&mut self, r: &mut Region, stmts: &[Stmt], tail: Option<&Expr>, span: mimic_syntax::Span, floor: usize, keep: bool) -> Option<Val> {
        let top = std::mem::replace(&mut self.top, false);
        let mark = self.env.len();
        for (i, s) in stmts.iter().enumerate() {
            // a run of independent calls the old path runs in parallel
            // (`let a = count(…)` `let b = count(…)`): each `let` embedded,
            // the first starting them all, the others taking their results
            let mut fork = Vec::new();
            if let Stmt::Let { mutable: false, value, .. } = s
                && self.inline_depth == 0
                && self.ctx == 0
                && self.views.is_empty()
                && !self.forking.contains(&(value as *const Expr))
            {
                let run = self.hints.fork_run(&stmts[i..]);
                if run.len() >= 2 && std::ptr::eq(run[0], value) {
                    self.forking.extend(run.iter().copied());
                    fork = run;
                }
            }
            // a text only looked into, kept as a view (see `view_lets`)
            if let Stmt::Let { name, mutable: false, ty: None, value, .. } = s
                && self.view_lets.contains(&id(s))
                && self.inline_depth == 0
                && self.ctx == 0
                && !self.forking.contains(&(value as *const Expr))
            {
                let mark = (r.insts.len(), self.env.len());
                if let Some(v) = self.text_view_let(r, value) {
                    self.env.push((name.clone(), v, Ty::View));
                    continue;
                }
                r.insts.truncate(mark.0);
                self.env.truncate(mark.1);
                self.view_missed = true;
            }
            match s {
                Stmt::Let { name, value, .. } if self.forking.contains(&(value as *const Expr)) => {
                    let lt = match self.spec.lets.get(&id(s)) {
                        Some(t) => Ty::of(self.p, *t),
                        None => self.ty(value),
                    };
                    let Some(lt) = lt else {
                        self.env.truncate(mark);
                        return None;
                    };
                    let Some(v) = self.embed_with(r, value, lt, &fork) else {
                        self.env.truncate(mark);
                        return None;
                    };
                    self.env.push((name.clone(), v, lt));
                }
                // a loop: the IR's, its state the variables it changes
                Stmt::While { cond, body, span: ws } => match self.while_loop(r, cond, body, *ws, floor) {
                    None => {
                        self.env.truncate(mark);
                        return None;
                    }
                    Some(None) => {}
                    // a loop that can `return`, in the function's own
                    // body: what it returned, or the rest of the body
                    Some(Some((returned, value))) => {
                        let v = if top && !keep { self.returned_or_rest(r, returned, value, &stmts[i + 1..], tail, span, floor, *ws) } else { self.why_not(format!("line {}:{}: a `return` inside a loop that is not in the function's own body (not covered yet)", ws.line, ws.col)).map(|_| value) };
                        self.env.truncate(mark);
                        return v;
                    }
                },
                // a `for` that can `return` (a block of its own names, then
                // the loop), in the function's own body
                Stmt::Expr(Expr { kind: ExprKind::Block(b), .. }) if top && !keep && b.tail.is_none() && hidden_lets(b) && matches!(b.stmts.last(), Some(Stmt::While { body, .. }) if block_returns(body)) => {
                    let Some((Stmt::While { cond, body, span: ws }, setup)) = b.stmts.split_last() else { unreachable!() };
                    if self.stmts_in(r, setup, None, b.span, floor, true).is_none() {
                        self.env.truncate(mark);
                        return None;
                    }
                    let v = match self.while_loop(r, cond, body, *ws, floor) {
                        Some(Some((returned, value))) => self.returned_or_rest(r, returned, value, &stmts[i + 1..], tail, span, floor, *ws),
                        _ => None,
                    };
                    self.env.truncate(mark);
                    return v;
                }
                // an `if` or a block holding a `return` (a loop inside that
                // can `return`, `if c { for x in xs { … return x … } }`), in
                // the function's own body: each branch followed by the rest
                Stmt::Expr(e) if top && !keep && self.ret_stmt_ok(e) => {
                    let v = self.ret_stmt(r, e, &stmts[i + 1..], tail, span, floor);
                    self.env.truncate(mark);
                    return v;
                }
                // `return e` in the function's own body (a branch of an `if`
                // above): its value the function's, what follows never runs
                Stmt::Return(e, rsp) if top && !keep && self.inline_depth == 0 && self.in_step == 0 => {
                    let ty = self.ret;
                    let v = match e {
                        Some(e) => self.value_as(r, e, ty),
                        None if ty == Ty::Unit => Some(self.emit(r, Ty::Unit, Op::Unit, *rsp)),
                        None => None,
                    };
                    self.env.truncate(mark);
                    return v;
                }
                // a block or an `if` run for what it changes (a `for`, a
                // branch assigning a variable): its changes carried out
                Stmt::Expr(e) if changes_vars(e) => {
                    if self.effect(r, e, floor).is_none() {
                        self.env.truncate(mark);
                        return None;
                    }
                }
                // a `let` the old path computes only where it is read (on
                // the right of an `and` / `or`): left to it
                Stmt::Let { name, mutable: false, ty: None, value, .. } if !self.retyped(s) && self.sink(name, value, &stmts[i + 1..], tail) => {
                    // (read once, where it is read: a lazy let, computed
                    // there as the old path does, only when that side runs)
                    if self.sink_lazy(name, value) {
                        continue;
                    }
                    if self.miss.is_none() && self.inline_depth == 0 {
                        self.miss = Some(format!("`let {name}` is computed only where it is read, on the right of an `and` / `or`"));
                    }
                    self.env.truncate(mark);
                    return None;
                }
                // `let b: [u8] = [x, y, …]` with numbers computed: the bytes
                // made at once, each checked to be one (Op::Join of bytes)
                Stmt::Let { name, mutable: false, ty: Some(_), value, .. }
                    if matches!(&value.kind, ExprKind::Array(xs) if !xs.is_empty() && xs.iter().all(|x| self.ty(x) == Some(Ty::I64)))
                        && self.spec.lets.get(&id(s)).is_some_and(|t| *t == mimic_check::types::Ty::Arr(mimic_check::types::El::U8, 0)) =>
                {
                    let ExprKind::Array(xs) = &value.kind else { return None };
                    let lt = Ty::List(mimic_check::types::Ty::Arr(mimic_check::types::El::U8, 0));
                    let mut ps = Vec::new();
                    for x in xs {
                        ps.push(crate::Piece::Num(self.expr(r, x)?));
                    }
                    let v = self.emit(r, lt, Op::Join(ps), value.span);
                    self.env.push((name.clone(), v, lt));
                }
                // a slice of bytes only measured and indexed after it: read
                // in place, never made
                Stmt::Let { name, mutable: false, ty: None, value, .. } if !self.retyped(s) && (self.view_of(value).is_some() || crate::views::slice_parts(value).is_some()) && self.view_ok(name, &stmts[i + 1..], tail) && self.view_let(r, name, value).is_some() => {}
                // a list used only inside array expressions: never built,
                // fused where it is read (by the embedded expressions)
                Stmt::Let { name, mutable: false, ty: None, value, .. } if !self.retyped(s) && self.lazy(name, value, &stmts[i + 1..], tail) => {}
                // `let x = v else { …; return e }` in the function's own
                // body: an `if` on whether `v` is `Some`/`Ok`, the rest of
                // the body with `x` its value one branch, the `else` block
                // giving `e` the other
                Stmt::LetElse { name, ty: None, value, els, span: ls } if top && self.inline_depth == 0 && self.in_step == 0 => {
                    let v = self.let_else(r, s, name, value, els, &stmts[i + 1..], tail, *ls);
                    self.env.truncate(mark);
                    return v;
                }
                // (`let mut ri = [0 0]` given to C, which writes its
                // results into it through a pointer, `unsafe { f(ri, …) }`:
                // the old path's, where the variable is that memory)
                // `let mut x = v`: a value the assignments after it bind
                // anew (`x = e`; `x[i] = e` a `put`), each a value of its
                // own as a `let` is (no variable is ever shadowed, so the
                // latest binding is the variable). Only where every
                // assignment is in this block (see Stmt::Assign) and no
                // lambda reads it (which would see it as when it was made).
                // `let m: [i64: i64] = [:]`, `let mut m: [str: f64] = …`: the
                // map its declaration says (an empty literal made typed by
                // the old path)
                Stmt::Let { name, mutable, ty: Some(_), value, .. }
                    if matches!(self.spec.lets.get(&id(s)), Some(mimic_check::types::Ty::Map(_))) && (!*mutable || !self.lent_to_c(name, &stmts[i + 1..], tail)) =>
                {
                    let lt = Ty::of(self.p, *self.spec.lets.get(&id(s))?)?;
                    let v = if self.ty(value) == Some(lt) { self.expr(r, value)? } else { self.embed_as(r, value, lt)? };
                    self.env.push((name.clone(), v, lt));
                }
                // `let mut x: T = v`: the type it declares, `v` converted
                // to it where it is another (`let mut s: f64 = 0`)
                Stmt::Let { name, mutable: true, ty: Some(_), value, .. } if !self.lent_to_c(name, &stmts[i + 1..], tail) => {
                    let lt = Ty::of(self.p, *self.spec.lets.get(&id(s))?)?;
                    let v = if self.ty(value) == Some(lt) { self.expr(r, value)? } else { self.embed_as(r, value, lt)? };
                    if self.types[v.0 as usize] != lt {
                        return None;
                    }
                    self.env.push((name.clone(), v, lt));
                }
                // (a lambda reading it sees it as it is where the lambda is
                // made, as a value the IR binds anew at each assignment)
                Stmt::Let { name, mutable: true, ty: None, value, .. } if !self.lent_to_c(name, &stmts[i + 1..], tail) => {
                    let vt = self.ty(value)?;
                    let lt = self.spec.lets.get(&id(s)).and_then(|t| Ty::of(self.p, *t));
                    // a short list kept in registers made the start of a
                    // list that grows on the heap (`let mut out = [0]`, then
                    // pushes): put on the heap once
                    if let Some(lt @ Ty::List(mimic_check::types::Ty::Arr(el, 0))) = lt
                        && matches!(vt, Ty::Agg(a) if crate::short_list(a).is_some_and(|(e, _)| e == el && e != mimic_check::types::El::Bool))
                    {
                        // (of i64: its numbers made a list whole, which the
                        // pushes after it may join: crate::join)
                        let v = match self.short_join(r, value, lt) {
                            Some(v) => v,
                            None => self.embed_as(r, value, lt)?,
                        };
                        self.env.push((name.clone(), v, lt));
                        continue;
                    }
                    // a record in registers, the variable later given
                    // others of its kind of other shapes: on the heap
                    if let Some(lt) = lt.filter(|lt| self.regs_to_rec(vt, *lt)) {
                        let v = self.value_as(r, value, lt)?;
                        self.env.push((name.clone(), v, lt));
                        continue;
                    }
                    let v = self.expr(r, value)?;
                    if self.spec.lets.get(&id(s)).is_some_and(|t| Ty::of(self.p, *t) != Some(vt)) {
                        return self.why_not(format!("line {}:{}: `let mut {name}` holds another type than its value's", value.span.line, value.span.col)).map(|_| v);
                    }
                    self.env.push((name.clone(), v, vt));
                }
                // an assignment in the block that holds its variable's
                // `let mut` (one in a branch or a loop body would be lost
                // with the branch's bindings: the old path's)
                Stmt::Assign { name, index, value, span: asp } => {
                    let at = self.env.iter().rposition(|(n, ..)| n == name)?;
                    if at < floor {
                        if self.miss.is_none() && self.inline_depth == 0 {
                            self.miss = Some(format!("line {}:{}: `{name}` is assigned where its change cannot be carried out (an expression's block)", asp.line, asp.col));
                        }
                        return None;
                    }
                    let (_, cur, t) = self.env[at].clone();
                    let nv = match index {
                        // (a record in registers given to a variable
                        // holding it on the heap: put there)
                        None if self.ty(value).is_some_and(|vt| self.regs_to_rec(vt, t)) => self.value_as(r, value, t)?,
                        None => {
                            let v = self.expr(r, value)?;
                            if self.ty(value)? != t {
                                return None;
                            }
                            v
                        }
                        // `xs[i] = x` of a short list of numbers kept in
                        // registers: its element replaced (checked)
                        Some(ix) if matches!(t, Ty::Agg(ct) if crate::short_list(ct).is_some()) => {
                            let Ty::Agg(ct) = t else { return None };
                            let (el, _) = crate::short_list(ct)?;
                            if self.ty(ix)? != Ty::I64 || self.ty(value)? != Ty::of_el_ir(el) {
                                return None;
                            }
                            let iv = self.expr(r, ix)?;
                            let x = self.expr(r, value)?;
                            self.emit(r, t, Op::SetAt(cur, iv, x), *asp)
                        }
                        // `xs[i] = x` of a list of records, texts or lists:
                        // the element replaced (the list keeps a reference
                        // of its own to x), in place where the list is held
                        // once
                        Some(ix) if matches!(t, Ty::List(mimic_check::types::Ty::Arr(mimic_check::types::El::Obj(_) | mimic_check::types::El::Rows(_), 0))) => {
                            let Ty::List(mimic_check::types::Ty::Arr(el, _)) = t else { return None };
                            let et = Ty::of(self.p, mimic_check::types::Ty::of_el(el))?;
                            if (matches!(et, Ty::Agg(_)) && !matches!(el, mimic_check::types::El::Obj(_))) || self.ty(ix)? != Ty::I64 || self.ty(value)? != et {
                                return None;
                            }
                            let iv = self.expr(r, ix)?;
                            let x = self.expr(r, value)?;
                            self.emit(r, t, Op::Put { list: cur, index: iv, value: x, moved: false }, *asp)
                        }
                        // `m[k] = v` of a map whose values are numbers or
                        // truth values: a put, in place where the map is
                        // held once
                        Some(ix) if matches!(t, Ty::Rec(mimic_check::types::Ty::Map(_))) => {
                            let Ty::Rec(m) = t else { return None };
                            if !crate::map_put_ok(m, self.ty(ix)?, self.ty(value)?) {
                                self.why_not(format!("line {}:{}: `{name}[…] = …` on a `{}` of other kinds (not covered yet)", asp.line, asp.col, mimic_check::types::show(self.p, m)));
                                return None;
                            }
                            match self.map_cell(r, name, cur, t, ix, value, *asp) {
                                Some(v) => v,
                                None => {
                                    let iv = self.expr(r, ix)?;
                                    let x = self.expr(r, value)?;
                                    self.emit(r, t, Op::Put { list: cur, index: iv, value: x, moved: false }, *asp)
                                }
                            }
                        }
                        // `xs[i] = x` of a list of i64, of bytes or of f64
                        // on the heap: a put
                        Some(ix) => {
                            let want = match t {
                                Ty::List(mimic_check::types::Ty::Arr(mimic_check::types::El::I64 | mimic_check::types::El::U8, 0)) => Ty::I64,
                                Ty::List(mimic_check::types::Ty::Arr(mimic_check::types::El::F64, 0)) => Ty::F64,
                                _ => {
                                    self.why_not(format!("line {}:{}: `{name}[…] = …` on a `{}` (not covered yet)", asp.line, asp.col, t.name()));
                                    return None;
                                }
                            };
                            if self.ty(ix)? != Ty::I64 || self.ty(value)? != want {
                                return None;
                            }
                            let iv = self.expr(r, ix)?;
                            let x = self.expr(r, value)?;
                            self.emit(r, t, Op::Put { list: cur, index: iv, value: x, moved: false }, *asp)
                        }
                    };
                    self.env.push((name.clone(), nv, t));
                }
                Stmt::Let { name, mutable: false, ty, value, .. } => {
                    if ty.is_none()
                        && !self.retyped(s)
                        && let Some(v) = self.counted_let(r, name, value, &stmts[i + 1..], tail)
                    {
                        let t = self.types[v.0 as usize];
                        self.env.push((name.clone(), v, t));
                        continue;
                    }
                    let vt = self.ty(value)?;
                    let lt = self.spec.lets.get(&id(s)).and_then(|t| Ty::of(self.p, *t));
                    // (a type the `let` takes though none is written: a list
                    // of whole numbers the code generator proved bytes,
                    // `types::ByteSlots`, converted as a declared one is)
                    let ty_given = ty.is_some() || matches!((lt, vt), (Some(Ty::List(a)), Ty::List(b)) if a != b);
                    // a number converted to the sized whole number declared
                    // (`let b: u8 = x & 255`, checked): the old path's conversion
                    let to_list = |t: Ty| matches!(t, Ty::List(mimic_check::types::Ty::Arr(mimic_check::types::El::U8 | mimic_check::types::El::I32 | mimic_check::types::El::Int(_) | mimic_check::types::El::I64 | mimic_check::types::El::F64, 0)));
                    // `let b: [u8] = ⍳ n ¨ (k => …)`: the map written as bytes
                    // in its own loop, each value checked (as the old path's
                    // fused loop does), not made as numbers and converted
                    if ty_given
                        && lt == Some(Ty::List(mimic_check::types::Ty::Arr(mimic_check::types::El::U8, 0)))
                        && vt == Ty::List(mimic_check::types::Ty::Arr(mimic_check::types::El::I64, 0))
                    {
                        let (mark, env_mark) = (r.insts.len(), self.env.len());
                        if let Some(t) = self.tree(r, value).filter(|t| !matches!(t, Tree::Leaf(..)))
                            && let Some(lt) = lt
                        {
                            let v = self.emit(r, lt, Op::Map(t), value.span);
                            self.env.push((name.clone(), v, lt));
                            continue;
                        }
                        r.insts.truncate(mark);
                        self.env.truncate(env_mark);
                    }
                    // (a number of one kind given to another: converted here)
                    if ty_given
                        && let Some(lt) = lt
                        && lt != vt
                        && lt.is_num()
                        && vt.is_num()
                        && !matches!(lt, Ty::Bool)
                        && !matches!(vt, Ty::Bool)
                    {
                        let x = self.expr(r, value)?;
                        let v = self.emit(r, lt, Op::Convert(x), value.span);
                        self.env.push((name.clone(), v, lt));
                        continue;
                    }
                    // a list of numbers made the list declared (`let c: [u8 × 4]
                    // = [1 2 3 4]`, a color literal, `let b: [u8] = [x 0]`):
                    // in registers or on the heap, converted (checked) as the
                    // old path's `let` converts it (not one made a list of
                    // i64 or f64 on the heap: the old path's `let` does that)
                    let cplx_list = |t: Ty| matches!(t, Ty::List(mimic_check::types::Ty::Arr(mimic_check::types::El::C64 | mimic_check::types::El::C128, 0)));
                    let num_list = |t: Ty| to_list(t) || matches!(t, Ty::List(mimic_check::types::Ty::Arr(mimic_check::types::El::F32, 0))) || matches!(t, Ty::Agg(a) if crate::short_list(a).is_some());
                    if ty_given
                        && let Some(lt) = lt
                        && ((matches!(lt, Ty::Int(_)) && vt.is_num()) || (matches!(lt, Ty::I64 | Ty::F64) && matches!(vt, Ty::Int(_))) || (to_list(lt) && to_list(vt) && matches!(lt, Ty::List(mimic_check::types::Ty::Arr(mimic_check::types::El::U8 | mimic_check::types::El::Int(_), _))) != matches!(vt, Ty::List(mimic_check::types::Ty::Arr(mimic_check::types::El::U8 | mimic_check::types::El::Int(_), _)))) || (num_list(lt) && num_list(vt) && !matches!(lt, Ty::List(mimic_check::types::Ty::Arr(mimic_check::types::El::I64 | mimic_check::types::El::F64, _))))
                            // (a value of a type known only when running bound
                            // where a type is declared, `let file: [u8] =
                            // flatten(parts)`: converted and checked, as the old
                            // path's `let` does)
                            || matches!(vt, Ty::Rec(mimic_check::types::Ty::Dyn | mimic_check::types::Ty::Arr(mimic_check::types::El::Dyn, 0)))
                            // (a complex number of the other width, or a real one,
                            // bound where one is declared: `let a: c64 = 0.1j0.2`)
                            || (matches!(lt, Ty::Cplx(_)) && (vt.is_num() || matches!(vt, Ty::Cplx(_))))
                            // (and a list of them: `let h: [c64] = [1j1 2j0]`)
                            || (cplx_list(lt) && cplx_list(vt)))
                        && vt != lt
                    {
                        let v = self.embed_as(r, value, lt)?;
                        if self.types[v.0 as usize] != lt {
                            return None;
                        }
                        self.env.push((name.clone(), v, lt));
                        continue;
                    }
                    let v = self.expr(r, value)?;
                    // a declared type that converts the value: not covered yet
                    if ty_given && lt != Some(vt) {
                        return None;
                    }
                    // a sized list longer than registers hold: its length is
                    // checked by the old path's `let`, unless written in the
                    // value itself (`⍳ 81 ¨ f` bound to a `[i64 × 81]`)
                    if let Some(mimic_syntax::ast::Type::Sized(_, n, _)) = ty
                        && matches!(vt, Ty::List(_))
                        && crate::escape::expr_len(value) != Some(*n)
                    {
                        return None;
                    }
                    self.env.push((name.clone(), v, vt));
                }
                Stmt::Expr(e) => {
                    self.expr(r, e)?;
                }
                // `let (a, b) = f(…)` of a tuple holding values on the heap:
                // the call gives its parts (no tuple made), each its own value
                Stmt::LetTuple { names, value, .. } if let Some(es) = self.call_parts(value) => {
                    let ExprKind::Call { .. } = &value.kind else { return None };
                    let tt = *self.spec.exprs.get(&id(value))?;
                    if names.len() > es.len() {
                        return None;
                    }
                    let v = self.call(r, value, Ty::Parts(tt))?;
                    // (every part taken, a name or not: one on the heap not
                    // named is released at once)
                    for (k, pt) in es.iter().enumerate() {
                        let x = self.emit(r, *pt, Op::Part(v, k as u32), value.span);
                        let n = names.get(k).map(String::as_str).unwrap_or("_");
                        if n == "_" {
                            continue;
                        }
                        if self.spec.tuple_lets.get(&(id(s), k)).and_then(|t| Ty::of(self.p, *t)) != Some(*pt) {
                            return None;
                        }
                        self.env.push((n.to_string(), x, *pt));
                    }
                }
                // `let (cs, n) = (s.cs, ≢ s.cs - 1)`: a tuple written out,
                // each part its own value (no tuple made), all evaluated
                // before any is bound (`let (a, b) = (b, a)` swaps)
                Stmt::LetTuple { names, value, .. } if matches!(&value.kind, ExprKind::Tuple(xs) if xs.len() == names.len()) => {
                    let ExprKind::Tuple(xs) = &value.kind else { return None };
                    let mut bound = Vec::new();
                    for (k, x) in xs.iter().enumerate() {
                        let v = self.expr(r, x)?;
                        if names[k] == "_" {
                            continue;
                        }
                        let vt = self.ty(x)?;
                        // the name's own type is the part's (no conversion yet)
                        if self.spec.tuple_lets.get(&(id(s), k)).and_then(|t| Ty::of(self.p, *t)) != Some(vt) {
                            return None;
                        }
                        bound.push((names[k].clone(), v, vt));
                    }
                    self.env.extend(bound);
                }
                // `let (a, b) = s` of a loop's state kept as its parts
                Stmt::LetTuple { names, value, .. } if let Some(v) = self.virt_of(value) => {
                    if names.len() > self.virt[v].tys.len() {
                        return None;
                    }
                    let mut bound = Vec::new();
                    for (k, n) in names.iter().enumerate() {
                        if n == "_" {
                            continue;
                        }
                        let pt = self.virt[v].tys[k];
                        if self.spec.tuple_lets.get(&(id(s), k)).and_then(|t| Ty::of(self.p, *t)) != Some(pt) {
                            return None;
                        }
                        let x = self.virt_part(r, v, k, value.span)?;
                        bound.push((n.clone(), x, pt));
                    }
                    self.env.extend(bound);
                }
                // `let (a, b) = s` of a tuple on the heap: its parts read
                Stmt::LetTuple { names, value, .. } if matches!(self.ty(value), Some(Ty::Rec(mimic_check::types::Ty::Tup(_)))) => {
                    let tt = self.ty(value)?;
                    let Ty::Rec(t) = tt else { return None };
                    let ps = crate::heap_tuple(self.p, t)?;
                    if names.len() > ps.len() {
                        return None;
                    }
                    let v = self.expr(r, value)?;
                    for (k, n) in names.iter().enumerate() {
                        if n == "_" {
                            continue;
                        }
                        let pt = ps[k];
                        if self.spec.tuple_lets.get(&(id(s), k)).and_then(|t| Ty::of(self.p, *t)) != Some(pt) {
                            return None;
                        }
                        let x = self.emit(r, pt, Op::Field { base: v, tid: usize::MAX, var: None, k: k as u32, borrow: false, take: false }, value.span);
                        self.env.push((n.clone(), x, pt));
                    }
                }
                // `let (a, b) = t` of a tuple kept in registers: its parts
                Stmt::LetTuple { names, value, .. } => {
                    let v = self.expr(r, value)?;
                    let Ty::Agg(t) = self.types[v.0 as usize] else { return None };
                    let ps = crate::parts(self.p, t)?;
                    if names.len() > ps.len() {
                        return None;
                    }
                    for (k, n) in names.iter().enumerate() {
                        if n == "_" {
                            continue;
                        }
                        let pt = Ty::of(self.p, ps[k])?;
                        // the name's own type is the part's (no conversion yet)
                        if self.spec.tuple_lets.get(&(id(s), k)).and_then(|t| Ty::of(self.p, *t)) != Some(pt) {
                            return None;
                        }
                        let x = self.emit(r, pt, Op::Get(v, k as u32), value.span);
                        self.env.push((n.clone(), x, pt));
                    }
                }
                _ => {
                    let what = match s {
                        Stmt::Let { name, mutable: true, ty: Some(_), .. } => format!("`let mut {name}` given to C, or with a declared type its value is not converted to"),
                        Stmt::Let { name, mutable: true, .. } => format!("`let mut {name}` given to C"),
                        Stmt::Return(..) => "a `return`".to_string(),
                        Stmt::Break(_) => "a `break` outside the statements of a loop's body".to_string(),
                        Stmt::LetElse { .. } => "a `let … else` inside a loop, branch or inlined body".to_string(),
                        _ => "a statement".to_string(),
                    };
                    let sp = stmt_span(s);
                    self.why_not(format!("line {}:{}: {what} (not covered yet)", sp.line, sp.col));
                    return None;
                }
            }
        }
        // the end of a branch of a statement holding a `return`: its tail
        // run for what it does, then what follows the statement
        if top && !keep && let Some(c) = self.cont.pop() {
            let v = self.then_rest(r, c, tail, floor);
            self.cont.push(c);
            self.env.truncate(mark);
            return v;
        }
        let v = match tail {
            // (a block's last `if`, run for what it changes)
            Some(t) if keep && changes_vars(t) => {
                self.effect(r, t, floor)?;
                self.emit(r, Ty::Unit, Op::Unit, span)
            }
            Some(t) => {
                let saved = std::mem::replace(&mut self.tail_top, if top { t as *const Expr } else { std::ptr::null() });
                let v = self.expr(r, t);
                self.tail_top = saved;
                v?
            }
            None => self.emit(r, Ty::Unit, Op::Unit, span),
        };
        if !keep {
            self.env.truncate(mark);
        }
        Some(v)
    }

    /// Whether `e` gives the function's result from its own body (see
    /// `tail_top`): taken, so what it holds is not.
    fn at_top(&mut self, e: &Expr) -> bool {
        let t = std::mem::replace(&mut self.tail_top, std::ptr::null());
        std::ptr::eq(t, e) && self.inline_depth == 0 && self.in_step == 0
    }

    /// A branch of an `if` or `match` giving `e`'s value (`top`: the
    /// function's, from its own body).
    /// Whether `e` stops the program (its type `never`: `panic(…)`).
    fn stops(&self, e: &Expr) -> bool {
        matches!(self.spec.exprs.get(&id(e)), Some(mimic_check::types::Ty::Never))
    }

    /// The expression a branch is when it only stops the program.
    fn stop_of<'e>(&self, e: &'e Expr) -> Option<&'e Expr> {
        match &e.kind {
            ExprKind::Block(b) if b.stmts.is_empty() => b.tail.as_deref().filter(|t| self.stops(t)),
            _ => self.stops(e).then_some(e),
        }
    }

    /// `if c { a } else { b }` where one branch only stops the program
    /// (`_ => panic(…)`, a match's last arm): `if c { stop }` (or `if
    /// c { } else { stop }`) as a statement, the other branch after it,
    /// giving the value. Otherwise none (nothing emitted that stays).
    fn if_stops(&mut self, r: &mut Region, cond: &Expr, then: &Block, els: &Expr, top: bool, span: mimic_syntax::Span) -> Option<Val> {
        let t_stop = if then.stmts.is_empty() { then.tail.as_deref().filter(|t| self.stops(t)) } else { None };
        let e_stop = self.stop_of(els);
        let (stop, then_stops) = match (t_stop, e_stop) {
            (Some(x), None) => (x, true),
            (None, Some(x)) => (x, false),
            _ => return None,
        };
        let c = self.expr(r, cond)?;
        let mut g = Region::default();
        let u = self.embed_as(&mut g, stop, Ty::Unit)?;
        g.result = Some(u);
        let mut o = Region::default();
        let ou = self.emit(&mut o, Ty::Unit, Op::Unit, span);
        o.result = Some(ou);
        let (t, f) = if then_stops { (g, o) } else { (o, g) };
        self.emit(r, Ty::Unit, Op::If { cond: c, then: t, els: f }, span);
        if then_stops {
            self.branch(r, els, top)
        } else {
            self.top = top;
            let v = self.block(r, then);
            self.top = false;
            v
        }
    }

    fn branch(&mut self, r: &mut Region, e: &Expr, top: bool) -> Option<Val> {
        let saved = std::mem::replace(&mut self.tail_top, if top { e as *const Expr } else { std::ptr::null() });
        let v = match &e.kind {
            ExprKind::Block(b) if top => {
                self.top = true;
                let v = self.block(r, b);
                self.top = false;
                v
            }
            _ => self.expr(r, e),
        };
        self.tail_top = saved;
        v
    }

    /// `match (a, b) { (p, q) => …, _ => … }` where the tuple is written
    /// out: each part computed once, in order, then the arms tested on the
    /// parts (a marker value in [`Lower::tuples`] stands for the tuple; a
    /// pattern naming it whole is not taken).
    fn match_parts(&mut self, r: &mut Region, e: &Expr, scrut: &Expr, arms: &[Arm], ty: Ty) -> Option<Val> {
        let ExprKind::Tuple(xs) = &scrut.kind else { return None };
        if arms.is_empty() || !arms.iter().all(|a| matches!(&a.pat, Pattern::Wild(_)) || matches!(&a.pat, Pattern::Tuple(ps, _) if ps.len() == xs.len())) {
            return None;
        }
        let mut parts = Vec::new();
        for x in xs {
            let t = self.ty(x)?;
            parts.push((self.expr(r, x)?, t));
        }
        // (the marker: a value never made, of no type the IR reads)
        let v = Val(self.next);
        self.next += 1;
        self.types.push(Ty::Unit);
        self.tuples.push((v, parts));
        let out = self.arms(r, v, Ty::Unit, arms, ty, e);
        self.tuples.pop();
        out
    }

    /// The parts a marker of [`Lower::tuples`] stands for.
    fn tuple_parts(&self, v: Val) -> Option<Vec<(Val, Ty)>> {
        self.tuples.iter().rev().find(|(m, _)| *m == v).map(|(_, ps)| ps.clone())
    }

    /// `match v { Some(x) => a, None => b }` (or `Ok(x)`, and `Err(_)`
    /// or `_`) of an `Option` or `Result` on the heap: an `if` on whether
    /// it is `Some`/`Ok`, `x` its value in that arm.
    fn match_ok(&mut self, r: &mut Region, e: &Expr, scrut: &Expr, arms: &[mimic_syntax::ast::Arm], ty: Ty) -> Option<Val> {
        use mimic_syntax::ast::Pattern;
        let top = self.at_top(e);
        if arms.len() != 2 || arms.iter().any(|a| a.guard.is_some()) {
            return None;
        }
        let vt = *self.spec.exprs.get(&id(scrut))?;
        let mimic_check::types::Ty::Obj(oid) = vt else { return None };
        let td = &self.p.types[mimic_check::types::obj_tid(oid)];
        if !matches!(td.decl.kind, mimic_syntax::ast::TypeKind::Union(_)) {
            return None;
        }
        let (ok, no) = match td.decl.name.as_str() {
            "Option" => ("Some", "None"),
            "Result" => ("Ok", "Err"),
            _ => return None,
        };
        let last = |p: &[String]| p.last().cloned().unwrap_or_default();
        // the arm for `Some`/`Ok`: its pattern for the value
        let ok_arm = |p: &Pattern| match p {
            Pattern::Variant { path, args, .. } if last(path) == ok && args.len() == 1 && matches!(args[0], Pattern::Bind(..) | Pattern::Wild(_)) => Some(()),
            _ => None,
        };
        // the other: `None`, `Err(_)`, `_`
        let other = |p: &Pattern| match p {
            Pattern::Wild(_) => true,
            Pattern::Variant { path, args, .. } => last(path) == no && (args.is_empty() && no == "None" || args.len() == 1 && matches!(args[0], Pattern::Wild(_))),
            _ => false,
        };
        let k = if ok_arm(&arms[0].pat).is_some() && other(&arms[1].pat) {
            0
        } else if ok_arm(&arms[1].pat).is_some() && other(&arms[0].pat) {
            1
        } else {
            return None;
        };
        // the value bound: of a type the IR has (its pattern's own type)
        let bound = match &arms[k].pat {
            Pattern::Variant { args, .. } => match &args[0] {
                Pattern::Bind(n, _) => {
                    let pt = Ty::of(self.p, *self.spec.binds.get(&id(&args[0]))?)?;
                    if !matches!(pt, Ty::I64 | Ty::F64 | Ty::Bool | Ty::Int(_) | Ty::F32 | Ty::Cplx(_) | Ty::List(_) | Ty::Rec(_)) {
                        return None;
                    }
                    Some((n.clone(), pt))
                }
                _ => None,
            },
            _ => return None,
        };
        let opt = if self.ty(scrut) == Some(Ty::Rec(vt)) { self.expr(r, scrut)? } else { self.embed_as(r, scrut, Ty::Rec(vt))? };
        let c = self.emit(r, Ty::Bool, Op::IsOk(opt), e.span);
        let mark = self.env.len();
        let mut then = Region::default();
        if let Some((n, pt)) = &bound {
            let x = self.emit(&mut then, *pt, Op::Payload(opt), e.span);
            self.env.push((n.clone(), x, *pt));
        }
        let tv = self.branch(&mut then, &arms[k].body, top);
        self.env.truncate(mark);
        let tv = tv?;
        let mut els = Region::default();
        let ev = self.branch(&mut els, &arms[1 - k].body, top);
        let ev = ev?;
        if ty != Ty::Unit && (self.types[tv.0 as usize] != ty || self.types[ev.0 as usize] != ty) {
            return None;
        }
        then.result = Some(tv);
        els.result = Some(ev);
        Some(self.emit(r, ty, Op::If { cond: c, then, els }, e.span))
    }

    /// [`Self::stmts`]' `let name = value else { els }`, `rest` and `tail`
    /// after it.
    #[allow(clippy::too_many_arguments)]
    fn let_else(&mut self, r: &mut Region, s: &Stmt, name: &str, value: &Expr, els: &Block, rest: &[Stmt], tail: Option<&Expr>, span: mimic_syntax::Span) -> Option<Val> {
        // the `else` block: statements, then `return e` (or `return` of a
        // function giving nothing)
        let (Some(Stmt::Return(ret, _)), None) = (els.stmts.last(), &els.tail) else { return None };
        let before = &els.stmts[..els.stmts.len() - 1];
        // an `Option` or `Result` on the heap, its value of a type the IR has
        let vt = *self.spec.exprs.get(&id(value))?;
        let mimic_check::types::Ty::Obj(oid) = vt else { return None };
        let td = &self.p.types[mimic_check::types::obj_tid(oid)];
        if !matches!(td.decl.kind, mimic_syntax::ast::TypeKind::Union(_)) || !matches!(td.decl.name.as_str(), "Option" | "Result") {
            return None;
        }
        let pt = Ty::of(self.p, *self.spec.lets.get(&id(s))?)?;
        if !matches!(pt, Ty::I64 | Ty::F64 | Ty::Bool | Ty::Int(_) | Ty::F32 | Ty::Cplx(_) | Ty::List(_) | Ty::Rec(_)) {
            return None;
        }
        let opt = self.embed_as(r, value, Ty::Rec(vt))?;
        let c = self.emit(r, Ty::Bool, Op::IsOk(opt), span);
        let mark = self.env.len();
        let mut then = Region::default();
        let x = self.emit(&mut then, pt, Op::Payload(opt), span);
        self.env.push((name.to_string(), x, pt));
        self.top = true;
        let tv = self.stmts(&mut then, rest, tail, span);
        self.top = false;
        self.env.truncate(mark);
        let tv = tv?;
        then.result = Some(tv);
        let mut other = Region::default();
        let ev = self.stmts(&mut other, before, ret.as_ref(), els.span)?;
        other.result = Some(ev);
        let ty = self.types[tv.0 as usize];
        if self.types[ev.0 as usize] != ty {
            return None;
        }
        Some(self.emit(r, ty, Op::If { cond: c, then, els: other }, span))
    }

    /// `e` in the IR: its own operations where the IR covers it, else (a
    /// map, a reduction, a call of the runtime …) embedded whole, compiled
    /// by the old path where it stands. What a failed lowering emitted is
    /// taken back first, so nothing runs twice.
    fn expr(&mut self, r: &mut Region, e: &Expr) -> Option<Val> {
        if let Some((t, ty)) = self.tail_as
            && std::ptr::eq(t, e)
        {
            return self.embed_as(r, e, ty);
        }
        let (mark, env_mark) = (r.insts.len(), self.env.len());
        let v = match self.lower(r, e) {
            Some(v) => v,
            None => {
                r.insts.truncate(mark);
                self.env.truncate(env_mark);
                self.embed(r, e)?
            }
        };
        // (`--verify-opt`: a number proven a byte where it is written into
        // a list, checked to be one)
        if crate::verify_opt() && self.types.get(v.0 as usize) == Some(&Ty::I64) && self.hints.verify_byte(e) {
            let s = e.span;
            let (zero, top) = (self.emit(r, Ty::I64, Op::Int(0), s), self.emit(r, Ty::I64, Op::Int(255), s));
            let below = self.emit(r, Ty::Bool, Op::Bin(BinOp::Lt, v, zero), s);
            let above = self.emit(r, Ty::Bool, Op::Bin(BinOp::Gt, v, top), s);
            let bad = self.emit(r, Ty::Bool, Op::Bin(BinOp::Or, below, above), s);
            let msg = format!("--verify-opt: byte narrowing: a number the compiler proved a byte (0 … 255), written into a list, is not one (in `{}` at line {}:{})", self.p.fn_path(self.fid).join("::"), s.line, s.col);
            self.emit(r, Ty::Unit, Op::Check(bad, Box::leak(msg.into_boxed_str())), s);
        }
        Some(v)
    }

    /// Whether `let name = value` is lazy (see [`crate::Hints::lazy`]); if
    /// so it is recorded, in scope from here.
    /// A `let` whose type is not its value's though none is written: a
    /// list of whole numbers the code generator proved bytes
    /// (`types::ByteSlots`). It is bound as a declared one is: made, or
    /// converted, where it is bound, never left to be computed where read.
    fn retyped(&self, s: &Stmt) -> bool {
        let Stmt::Let { ty: None, value, .. } = s else { return false };
        matches!((self.spec.lets.get(&id(s)), self.spec.exprs.get(&id(value))), (Some(a @ mimic_check::types::Ty::Arr(..)), Some(b @ mimic_check::types::Ty::Arr(..))) if a != b)
    }

    fn sink(&mut self, name: &str, value: &Expr, rest: &[Stmt], tail: Option<&Expr>) -> bool {
        let scope: Vec<(String, Ty)> = self.env.iter().filter(|(_, v, _)| v.0 < LAZY).map(|(n, _, t)| (n.clone(), *t)).collect();
        self.hints.sink(name, value, rest, tail, &scope)
    }

    /// `let name = b[lo ‥ hi]` of a list of bytes (or of a view), or `let
    /// name = v` of a view, its reads checked by [`Lower::view_ok`]: the
    /// list, the offset and the length kept, the slice checked to lie
    /// inside what it slices as a made one is, and nothing made.
    fn view_let(&mut self, r: &mut Region, name: &str, value: &Expr) -> Option<()> {
        // (a name for a whole list is no view: only slices and views)
        if self.view_of(value).is_none() && crate::views::slice_parts(value).is_none() {
            return None;
        }
        let key = value as *const Expr as usize;
        if self.deny.contains(&key) {
            return None;
        }
        let (b, off, len) = self.view_parts(r, value)?;
        let k = self.views.len();
        let bt = self.types[b.0 as usize];
        self.env.push((view_marker(k), b, bt));
        self.views.push(View { name: name.to_string(), base: b, off, len, el: view_el(bt), marker: self.env.len() - 1, key });
        Some(())
    }

    /// The list, offset and length of the bytes `e` stands for, none made:
    /// a view in scope, or `x[lo ‥ hi]` of bytes (`x` a list or a view)
    /// checked to lie inside `x` as a made slice is. Nothing emitted when
    /// it is neither.
    fn view_parts(&mut self, r: &mut Region, e: &Expr) -> Option<(Val, Val, Val)> {
        if let Some(k) = self.view_of(e) {
            return Some((self.views[k].base, self.views[k].off, self.views[k].len));
        }
        // (`b[lo ‥ hi]`, as the checker writes it, or `b ↑ n`, `b ↓ n`)
        let (base, cut) = crate::views::slice_parts(e)?;
        if !matches!(self.ty(base)?, Ty::List(t) if crate::views::viewable(t)) || self.ty(e)? != self.ty(base)? {
            return None;
        }
        let (lo_e, hi_e) = match cut {
            crate::views::Cut::Range(lo, hi) => (lo, hi),
            crate::views::Cut::Take(n) | crate::views::Cut::Drop(n) => (n, n),
        };
        let (mark, env_mark) = (r.insts.len(), self.env.len());
        let inner = self.view_of(base).map(|k| (self.views[k].base, self.views[k].off, self.views[k].len));
        let lowered = (|| {
            let b = match inner {
                Some((b, ..)) => b,
                None => self.direct(r, base)?,
            };
            let lo = self.expr(r, lo_e)?;
            let hi = if matches!(cut, crate::views::Cut::Range(..)) { self.expr(r, hi_e)? } else { lo };
            Some((b, lo, hi))
        })();
        let lowered = lowered.filter(|(_, lo, hi)| self.types[lo.0 as usize] == Ty::I64 && self.types[hi.0 as usize] == Ty::I64);
        let Some((b, lo, hi)) = lowered else {
            r.insts.truncate(mark);
            self.env.truncate(env_mark);
            return None;
        };
        let s = e.span;
        let n = match inner {
            Some((_, _, n)) => n,
            None => self.emit(r, Ty::I64, Op::Len(b), s),
        };
        let zero = self.emit(r, Ty::I64, Op::Int(0), s);
        if !matches!(cut, crate::views::Cut::Range(..)) {
            // `↑ k` / `↓ k`: |k| at most the length, from the start, or from
            // the end when k is negative (never outside the list)
            let x = lo;
            // (the smallest i64 has no absolute value: stopped, as the
            // runtime stops it)
            let min = self.emit(r, Ty::I64, Op::Int(i64::MIN), s);
            let is_min = self.emit(r, Ty::Bool, Op::Bin(BinOp::Eq, x, min), s);
            self.emit(r, Ty::Unit, Op::Check(is_min, crate::COUNT_MIN), s);
            let minus = self.emit(r, Ty::I64, Op::Bin(BinOp::Sub, zero, x), s);
            let abs = self.emit(r, Ty::I64, Op::Bin(BinOp::Max, x, minus), s);
            let k = self.emit(r, Ty::I64, Op::Bin(BinOp::Min, abs, n), s);
            let sixty3 = self.emit(r, Ty::I64, Op::Int(63), s);
            let sign = self.emit(r, Ty::I64, Op::Bin(BinOp::Shr, x, sixty3), s);
            let neg = self.emit(r, Ty::I64, Op::Bin(BinOp::Sub, zero, sign), s);
            let rest = self.emit(r, Ty::I64, Op::Bin(BinOp::Sub, n, k), s);
            let (at, len) = if matches!(cut, crate::views::Cut::Take(_)) {
                (self.emit(r, Ty::I64, Op::Bin(BinOp::Mul, neg, rest), s), k)
            } else {
                let nk = self.emit(r, Ty::I64, Op::Bin(BinOp::Mul, neg, k), s);
                (self.emit(r, Ty::I64, Op::Bin(BinOp::Sub, k, nk), s), rest)
            };
            let off = match inner {
                Some((_, o, _)) => self.emit(r, Ty::I64, Op::Bin(BinOp::Add, o, at), s),
                None => at,
            };
            return Some((b, off, len));
        }
        // (none when hi <= lo; a slice of some bytes outside the list stops
        // the program, as the runtime's does)
        let d = self.emit(r, Ty::I64, Op::Bin(BinOp::Sub, hi, lo), s);
        let len = self.emit(r, Ty::I64, Op::Bin(BinOp::Max, d, zero), s);
        let some = self.emit(r, Ty::Bool, Op::Bin(BinOp::Gt, len, zero), s);
        let neg = self.emit(r, Ty::Bool, Op::Bin(BinOp::Lt, lo, zero), s);
        let past = self.emit(r, Ty::Bool, Op::Bin(BinOp::Gt, hi, n), s);
        let out = self.emit(r, Ty::Bool, Op::Bin(BinOp::Or, neg, past), s);
        let bad = self.emit(r, Ty::Bool, Op::Bin(BinOp::And, some, out), s);
        self.emit(r, Ty::Unit, Op::Check(bad, view_bounds(b, &self.types)), s);
        let off = match inner {
            Some((_, o, _)) => self.emit(r, Ty::I64, Op::Bin(BinOp::Add, o, lo), s),
            None => lo,
        };
        Some((b, off, len))
    }

    /// The bytes a view stands for made a list of their own (owned), where
    /// they are read whole.
    fn view_made(&mut self, r: &mut Region, k: usize, span: mimic_syntax::Span) -> Val {
        let (b, off, len) = (self.views[k].base, self.views[k].off, self.views[k].len);
        let t = self.types[b.0 as usize];
        let v = self.emit(r, t, Op::Join(vec![crate::Piece::Part(b, off, len)]), span);
        self.made.push((v, self.views[k].key));
        v
    }

    /// Whether `let name = …` (a slice of bytes, or a name for a view) may
    /// be a view: its bytes made a list at most once after it, not in a
    /// loop ([`crate::views::uses`]), a parameter taking a view handed it
    /// for free. (`MIMIC_BYTE_VIEWS=0`: only when every read is `≢` or an
    /// element.)
    fn view_ok(&mut self, name: &str, rest: &[Stmt], tail: Option<&Expr>) -> bool {
        if !crate::byte_views_on() {
            return view_reads(name, rest, tail);
        }
        let spec = self.spec.clone();
        let inl = self.inline_depth > 0;
        let hints = &mut *self.hints;
        let mut ok = |call: &Expr, j: usize| !inl && !spec.converts.contains(&(id(call), j)) && spec.calls.get(&id(call)).is_some_and(|k| hints.byte_views(k).get(j).copied().unwrap_or(false));
        crate::views::uses(name, rest, tail, false, &mut ok).is_some_and(|n| n <= 1)
    }

    /// What `xs[i]` of a list of `el` gives in the IR.
    fn el_read(&self, el: mimic_check::types::El) -> Option<Ty> {
        use mimic_check::types::El;
        Some(match el {
            El::F64 => Ty::F64,
            // a record or a row: a reference of its own (released at its
            // last use, as a field's is). Not a text: a function whose
            // last missing piece was `ts[i]` entered the IR with its text
            // work (`split`, `before`, a list of interpolated texts indexed
            // once), which the old path does better: url 20% and semver
            // 18-25% slower
            El::Obj(_) | El::Rows(_) => Ty::of(self.p, mimic_check::types::Ty::of_el(el))?,
            El::Str => return None,
            // (a sized whole number: of its type, read at its width)
            El::I32 | El::Int(_) => Ty::of(self.p, mimic_check::types::Ty::of_el(el))?,
            _ => Ty::I64,
        })
    }

    /// The slice read in place that `e` names, if it is one in scope.
    fn view_of(&self, e: &Expr) -> Option<usize> {
        let ExprKind::Path(p) = &e.kind else { return None };
        if p.len() != 1 {
            return None;
        }
        // (the innermost one still in scope: a function inlined may have
        // bound a view of the same name, out of scope once it returned)
        let k = (0..self.views.len()).rev().find(|&k| self.views[k].name == p[0] && self.env.get(self.views[k].marker).is_some_and(|(n, ..)| *n == view_marker(k)))?;
        let m = self.views[k].marker;
        (!self.env[m..].iter().any(|(n, ..)| *n == p[0])).then_some(k)
    }

    /// A `let` the old path computes only where it is read, once, on the
    /// right of an `and` / `or` ([`crate::Hints::sink`]): a lazy let, computed
    /// where it is read. Its lambdas' own parameters are its own.
    fn sink_lazy(&mut self, name: &str, value: &Expr) -> bool {
        let mut inside = Vec::new();
        Block { stmts: vec![], tail: Some(Box::new(value.clone())), span: value.span }.bound_names(&mut inside);
        let mut uses: Vec<(String, Val, Ty)> = Vec::new();
        let mut deps = Vec::new();
        let mut ok = true;
        value.walk(&mut |x| {
            if let ExprKind::Path(p) = &x.kind
                && p.len() == 1
                && !inside.contains(&p[0])
            {
                if self.virt_named(&p[0]).is_some() {
                    ok = false;
                }
                match self.env.iter().rev().find(|(n, ..)| *n == p[0]) {
                    Some((_, v, _)) if v.0 >= LAZY => deps.push((v.0 - LAZY) as usize),
                    Some((_, v, _)) if self.counted.contains(v) => ok = false,
                    Some((n, v, t)) => {
                        if !uses.iter().any(|(u, ..)| u == n) {
                            uses.push((n.clone(), *v, *t));
                        }
                    }
                    None if self.local_names.contains(&p[0]) => ok = false,
                    None => {}
                }
            }
        });
        let Some(t) = self.ty(value) else { return false };
        if !ok {
            return false;
        }
        let k = self.lazies.len() as u32;
        self.lazies.push(Lazy { name: name.to_string(), ty: t, expr: value as *const Expr, uses, deps, sunk: true });
        self.env.push((name.to_string(), Val(LAZY + k), t));
        true
    }

    fn lazy(&mut self, name: &str, value: &Expr, rest: &[Stmt], tail: Option<&Expr>) -> bool {
        let scope: Vec<(String, Ty)> = self.env.iter().filter(|(_, v, _)| v.0 < LAZY).map(|(n, _, t)| (n.clone(), *t)).collect();
        let lazies: Vec<(String, *const Expr)> =
            self.env.iter().filter(|(_, v, _)| v.0 >= LAZY).map(|(n, v, _)| (n.clone(), self.lazies[(v.0 - LAZY) as usize].expr)).collect();
        if !self.hints.lazy(name, value, rest, tail, &scope, &lazies) {
            return false;
        }
        // what it reads, as the variables are now
        let mut uses: Vec<(String, Val, Ty)> = Vec::new();
        let mut deps = Vec::new();
        let mut ok = true;
        value.walk(&mut |x| {
            if let ExprKind::Path(p) = &x.kind
                && p.len() == 1
            {
                if self.virt_named(&p[0]).is_some() {
                    ok = false;
                }
                match self.env.iter().rev().find(|(n, ..)| *n == p[0]) {
                    Some((_, v, _)) if v.0 >= LAZY => deps.push((v.0 - LAZY) as usize),
                    Some((_, v, _)) if self.counted.contains(v) => ok = false,
                    Some((n, v, t)) => {
                        if !uses.iter().any(|(u, ..)| u == n) {
                            uses.push((n.clone(), *v, *t));
                        }
                    }
                    None if self.local_names.contains(&p[0]) => ok = false,
                    None => {}
                }
            }
            // (a lambda's own parameters are not read from outside: the
            // old path declines a lazy let holding one anyway)
            if matches!(x.kind, ExprKind::Lambda { .. }) {
                ok = false;
            }
        });
        if !ok {
            return false;
        }
        let k = self.lazies.len() as u32;
        let t = self.ty(value).unwrap_or(Ty::Unit);
        self.lazies.push(Lazy { name: name.to_string(), ty: t, expr: value as *const Expr, uses, deps, sunk: false });
        self.env.push((name.to_string(), Val(LAZY + k), t));
        true
    }

    /// A call of a user function.
    fn call(&mut self, r: &mut Region, e: &Expr, ty: Ty) -> Option<Val> {
        let ExprKind::Call { callee, args } = &e.kind else { return None };
        let ExprKind::Path(path) = &callee.kind else { return None };
        // a variable holding a function: not covered yet
        if path.len() == 1 && self.env.iter().any(|(n, ..)| *n == path[0]) {
            return None;
        }
        // the prelude's `all` / `any` of truth values worked out there
        // (`all(⍳ n ¨ (i => a[i] == b[i]))`): the old path counts them as they
        // are computed, stopping at the first that decides, no list made
        if args.len() == 1
            && !matches!(args[0].kind, ExprKind::Path(_))
            && let Some(Resolved::Fn(g)) = self.p.lookup(self.module, path)
            && matches!(self.p.fns[g].name.as_str(), "all" | "any")
            && self.p.mods[self.p.fns[g].module].name == "prelude"
            && self.p.mods[self.p.fns[g].module].package == "std"
        {
            return self.embed(r, e);
        }
        // in a loop's step, a call handed a record: its body in place; in
        // a function's body made a loop, the call of itself: the next state
        let self_tail = self.tail_self.last().is_some_and(|t| matches!(self.p.lookup(self.module, path), Some(Resolved::Fn(g)) if g == t.0));
        if (self.in_step > 0 || self_tail)
            && !matches!(ty, Ty::Parts(_))
            && args.iter().any(|a| matches!(self.ty(a), Some(Ty::Rec(_))))
            && let Some(v) = self.inline_call(r, e)
        {
            return Some(v);
        }
        // a small function handed a list or giving one: its body in place,
        // so fusion, ownership and escape analysis see through the call
        let (mark, n_inl) = (r.insts.len(), self.inlined.len());
        // (a view handed to a parameter taking one: the call over views,
        // nothing made)
        if self.inline_depth == 0
            && self.tail_self.is_empty()
            && !matches!(ty, Ty::Parts(_))
            && crate::inline_calls()
            && self.worth_inlining(e, ty)
            && let Some(v) = self.inline_call(r, e)
        {
            // (a body that is only left to the old path gives the passes
            // nothing to work on: the call stays)
            if !r.insts[self.body_at.max(mark)..].iter().any(|i| ir_work(&i.op)) {
                r.insts.truncate(mark);
                self.inlined.truncate(n_inl);
                return self.call_as_is(r, e, ty);
            }
            if crate::why() {
                eprintln!("mimic: IR: `{}` lowered in place in `{}`", path.join("::"), self.p.fn_path(self.fid).join("::"));
            }
            return Some(v);
        }
        self.call_as_is(r, e, ty)
    }

    /// A call of a user function as a call (not lowered in place).
    fn call_as_is(&mut self, r: &mut Region, e: &Expr, ty: Ty) -> Option<Val> {
        let ExprKind::Call { callee, args } = &e.kind else { return None };
        let ExprKind::Path(path) = &callee.kind else { return None };
        let Some(Resolved::Fn(f)) = self.p.lookup(self.module, path) else { return None };
        // (a call's specialisation is looked up in the caller's types by
        // the code generator: none inside an inlined body)
        if !matches!(self.p.fns[f].kind, FnKind::User(_)) || !self.spec.calls.contains_key(&id(e)) || self.inline_depth > 0 {
            return None;
        }
        let views = self.call_views(e, ty);
        let mut vals = Vec::new();
        let mut extra = Vec::new();
        for (j, a) in args.iter().enumerate() {
            self.ty(a)?;
            if views.get(j).copied().unwrap_or(false) {
                let (b, off, len) = self.view_parts(r, a)?;
                vals.push(b);
                extra.extend([off, len]);
                continue;
            }
            vals.push(self.expr(r, a)?);
        }
        let key = self.spec.calls.get(&id(e))?.clone();
        let mut takes = self.hints.takes(&key);
        takes.resize(vals.len(), false);
        for (j, v) in views.iter().enumerate() {
            if *v {
                takes[j] = false;
            }
        }
        let views = if views.iter().any(|v| *v) { views } else { Vec::new() };
        vals.extend(extra);
        takes.resize(vals.len(), false);
        let moves = vec![false; vals.len()];
        let ctx = self.ctx;
        Some(self.emit(r, ty, Op::Call { site: id(e), callee: f, args: vals, takes, moves, ctx, views }, e.span))
    }

    /// For each argument of the call `e`, whether it is handed as a view of
    /// bytes: a view in scope or a slice of bytes, to a parameter taking
    /// one ([`crate::Hints::byte_views`]). Empty when none is.
    fn call_views(&mut self, e: &Expr, ty: Ty) -> Vec<bool> {
        let ExprKind::Call { args, .. } = &e.kind else { return Vec::new() };
        if !crate::byte_views_on() || self.inline_depth > 0 || matches!(ty, Ty::Parts(_)) {
            return Vec::new();
        }
        let Some(key) = self.spec.calls.get(&id(e)).cloned() else { return Vec::new() };
        if !args.iter().any(|a| self.view_of(a).is_some() || crate::views::slice_parts(a).is_some()) {
            return Vec::new();
        }
        let vs = self.hints.byte_views(&key);
        if vs.len() != args.len() {
            return Vec::new();
        }
        let out: Vec<bool> = args
            .iter()
            .enumerate()
            .map(|(j, a)| {
                // (of a list of the parameter's own kind: bytes handed
                // where `[i64]` is declared are converted, not viewed)
                let want = key.1.get(j).map(|t| Ty::List(*t));
                let of = match self.view_of(a) {
                    Some(k) => Some(self.types[self.views[k].base.0 as usize]),
                    None => crate::views::slice_parts(a).and_then(|(x, ..)| match self.view_of(x) {
                        Some(k) => Some(self.types[self.views[k].base.0 as usize]),
                        None => self.ty(x),
                    }),
                };
                vs[j] && !self.spec.converts.contains(&(id(e), j)) && of.is_some_and(|t| matches!(t, Ty::List(c) if crate::views::viewable(c)) && Some(t) == want)
            })
            .collect();
        if out.iter().any(|v| *v) { out } else { Vec::new() }
    }

    /// Whether the call `e` (giving `ty`) is worth lowering in place
    /// outside a loop's step: a user function (not this one, nor one that
    /// calls itself, directly or through others) of at most
    /// [`INLINE_SIZE`] expressions, handed a list or giving one (where a
    /// pass after lowering may then fuse, reuse or place a list on the
    /// stack across the call: a call of numbers alone LLVM inlines as well
    /// on its own), and at most [`INLINE_MAX`] bodies in the function.
    fn worth_inlining(&mut self, e: &Expr, ty: Ty) -> bool {
        let ExprKind::Call { callee, args } = &e.kind else { return false };
        let ExprKind::Path(path) = &callee.kind else { return false };
        let Some(Resolved::Fn(f)) = self.p.lookup(self.module, path) else { return false };
        let FnKind::User(d) = &self.p.fns[f].kind else { return false };
        if f == self.fid || self.inlined.len() >= INLINE_MAX {
            return false;
        }
        let list = |t: Option<Ty>| matches!(t, Some(Ty::List(_)));
        if !list(Some(ty)) && !args.iter().any(|a| list(self.ty(a))) {
            return false;
        }
        let mut size = 0usize;
        d.body.walk(&mut |_| size += 1);
        size <= INLINE_SIZE && !crate::calls_back(self.p, f)
    }

    /// One change of a list field, its values computed in `r`:
    /// `concat(field, x ⥊ [n])` of a number is `n` copies of it appended
    /// in place (no list made for them: `qoi`'s decoder, a run of pixels).
    fn change(&mut self, r: &mut Region, op: &str, rest: &[Expr]) -> Option<Vec<crate::Change>> {
        if op == "concat" {
            return self.appends(r, &rest[0]);
        }
        self.change1(r, op, rest).map(|c| vec![c])
    }

    /// `concat(field, e)` as the changes that append `e`'s numbers, in
    /// order, without making `e`: `push(a, x)` appends `a` then pushes `x`,
    /// `concat(a, b)` appends `a` then `b` (`qoi`'s `concat(s.out,
    /// push(flush, h))` made a list each pixel only to copy it).
    fn appends(&mut self, r: &mut Region, e: &Expr) -> Option<Vec<crate::Change>> {
        let list = Ty::List(mimic_check::types::Ty::Arr(mimic_check::types::El::I64, 0));
        // a short list of a length known only when running: its numbers
        // appended from registers (`flush`, bound by a `let`, or an `if`
        // choosing such lists written in place)
        if let ExprKind::Path(p) = &e.kind
            && p.len() == 1
            && let Some((_, v, _)) = self.env.iter().rev().find(|(n, ..)| *n == p[0])
            && self.counted.contains(v)
        {
            return Some(vec![crate::Change::Short(*v)]);
        }
        if matches!(e.kind, ExprKind::If { .. })
            && self.ty(e) == Some(list)
            && let Some(cap) = self.choice_len(e)
        {
            let mark = r.insts.len();
            match self.short_choice(r, e, cap) {
                Some(v) => return Some(vec![crate::Change::Short(v)]),
                None => r.insts.truncate(mark),
            }
        }
        let i64s = |l: &Self, x: &Expr| match l.ty(x) {
            Some(t) if t == list => true,
            Some(Ty::Agg(a)) => crate::short_list(a).is_some_and(|(el, _)| el == mimic_check::types::El::I64),
            _ => false,
        };
        if i64s(self, e)
            && let Some((op, args)) = self.prelude_change(e)
        {
            match op {
                "push" if i64s(self, &args[0]) && self.ty(&args[1]) == Some(Ty::I64) => {
                    let mut cs = self.appends(r, &args[0])?;
                    cs.push(crate::Change::Push(self.expr(r, &args[1])?));
                    return Some(cs);
                }
                "concat" if i64s(self, &args[0]) && i64s(self, &args[1]) => {
                    let mut cs = self.appends(r, &args[0])?;
                    cs.extend(self.appends(r, &args[1])?);
                    return Some(cs);
                }
                _ => {}
            }
        }
        self.change1(r, "concat", std::slice::from_ref(e)).map(|c| vec![c])
    }

    /// The most numbers an `if` choosing short lists of i64 gives, when
    /// each branch is one (kept in registers, its length known when
    /// compiling), the empty list `[]` or another such `if`, and they are
    /// not all of one length: `if run > 0 { [192 | run - 1] } else { [] }`.
    /// At most [`mimic_check::types::MAX_FIXED`] - 1 (one more part holds
    /// the length).
    fn choice_len(&self, e: &Expr) -> Option<u32> {
        fn lens(l: &Lower, e: &Expr, out: &mut Vec<u32>) -> Option<()> {
            match &e.kind {
                ExprKind::Block(b) if b.stmts.is_empty() => lens(l, b.tail.as_deref()?, out),
                ExprKind::Array(xs) if xs.is_empty() => {
                    out.push(0);
                    Some(())
                }
                ExprKind::If { cond, then, els: Some(els) } if then.stmts.is_empty() && l.ty(cond)? == Ty::Bool => {
                    lens(l, then.tail.as_deref()?, out)?;
                    lens(l, els, out)
                }
                _ => match l.ty(e)? {
                    Ty::Agg(a) if crate::short_list(a).is_some_and(|(el, _)| el == mimic_check::types::El::I64) => {
                        out.push(crate::short_list(a)?.1);
                        Some(())
                    }
                    _ => None,
                },
            }
        }
        let mut out = Vec::new();
        lens(self, e, &mut out)?;
        let cap = *out.iter().max()?;
        (out.iter().any(|&n| n != cap) && cap >= 1 && (cap as usize) < mimic_check::types::MAX_FIXED).then_some(cap)
    }

    /// Such an `if` (see [`Self::choice_len`]) as a value kept in
    /// registers: its length, then `cap` numbers (those past the length
    /// 0), each branch making its own.
    fn short_choice(&mut self, r: &mut Region, e: &Expr, cap: u32) -> Option<Val> {
        let ty = Ty::Agg(mimic_check::types::Ty::Arr(mimic_check::types::El::I64, cap + 1));
        match &e.kind {
            ExprKind::Block(b) if b.stmts.is_empty() => self.short_choice(r, b.tail.as_deref()?, cap),
            ExprKind::If { cond, then, els: Some(els) } => {
                let c = self.expr(r, cond)?;
                let mut t = Region::default();
                let tv = self.short_choice(&mut t, then.tail.as_deref()?, cap)?;
                t.result = Some(tv);
                let mut f = Region::default();
                let fv = self.short_choice(&mut f, els, cap)?;
                f.result = Some(fv);
                Some(self.emit(r, ty, Op::If { cond: c, then: t, els: f }, e.span))
            }
            _ => {
                let (v, n) = match &e.kind {
                    ExprKind::Array(xs) if xs.is_empty() => (None, 0),
                    _ => {
                        let v = self.expr(r, e)?;
                        let Ty::Agg(a) = self.types[v.0 as usize] else { return None };
                        let (el, n) = crate::short_list(a)?;
                        if el != mimic_check::types::El::I64 || n > cap {
                            return None;
                        }
                        (Some(v), n)
                    }
                };
                let mut parts = vec![self.emit(r, Ty::I64, Op::Int(n as i64), e.span)];
                for k in 0..cap {
                    parts.push(match v {
                        Some(v) if k < n => self.emit(r, Ty::I64, Op::Get(v, k), e.span),
                        _ => self.emit(r, Ty::I64, Op::Int(0), e.span),
                    });
                }
                Some(self.emit(r, ty, Op::Make(parts), e.span))
            }
        }
    }

    /// `let name = if … { [a] } else { [] }` (see [`Self::choice_len`]),
    /// every later read of `name` a list `concat` or `push` reads (what
    /// [`Self::appends`] appends from registers): bound to the value
    /// [`Self::short_choice`] makes, no list made for it.
    fn counted_let(&mut self, r: &mut Region, name: &str, value: &Expr, rest: &[Stmt], tail: Option<&Expr>) -> Option<Val> {
        if self.ty(value)? != Ty::List(mimic_check::types::Ty::Arr(mimic_check::types::El::I64, 0)) || !matches!(value.kind, ExprKind::If { .. }) {
            return None;
        }
        let cap = self.choice_len(value)?;
        // every read of the name a direct argument of the prelude's
        // `concat` (either) or `push` (its list), outside any lambda
        let named = |x: &Expr| matches!(&x.kind, ExprKind::Path(p) if p.len() == 1 && p[0] == name);
        let (mut all, mut good, mut lambda) = (0usize, 0usize, false);
        let block = Block { stmts: rest.to_vec(), tail: tail.map(|t| Box::new(t.clone())), span: value.span };
        block.walk(&mut |x| {
            if named(x) {
                all += 1;
            }
            if let ExprKind::Lambda { body, .. } = &x.kind {
                body.walk(&mut |y| lambda |= named(y));
            }
            if let Some((op, args)) = self.prelude_change(x) {
                match op {
                    "concat" => good += args.iter().filter(|a| named(a)).count(),
                    "push" => good += usize::from(named(&args[0])),
                    _ => {}
                }
            }
        });
        if lambda || all == 0 || good != all {
            return None;
        }
        let mark = r.insts.len();
        match self.short_choice(r, value, cap) {
            Some(v) => {
                self.counted.push(v);
                Some(v)
            }
            None => {
                r.insts.truncate(mark);
                None
            }
        }
    }

    /// The short list `v` (see [`Self::short_choice`]) made a list of i64
    /// of its own: its numbers, then its first length of them.
    fn counted_list(&mut self, r: &mut Region, v: Val, span: mimic_syntax::Span) -> Option<Val> {
        let Ty::Agg(a) = self.types[v.0 as usize] else { return None };
        let (_, n) = crate::short_list(a)?;
        let list = Ty::List(mimic_check::types::Ty::Arr(mimic_check::types::El::I64, 0));
        let len = self.emit(r, Ty::I64, Op::Get(v, 0), span);
        let mut ps = Vec::new();
        for k in 1..n {
            ps.push(crate::Piece::Num(self.emit(r, Ty::I64, Op::Get(v, k), span)));
        }
        let all = self.emit(r, list, Op::Join(ps), span);
        Some(self.emit(r, list, Op::Join(vec![crate::Piece::Take(all, len)]), span))
    }

    fn change1(&mut self, r: &mut Region, op: &str, rest: &[Expr]) -> Option<crate::Change> {
        if op == "concat"
            && let ExprKind::Prim { prim: Prim::Reshape, args } = &rest[0].kind
            && args.len() == 2
            && let ExprKind::Array(dims) = &args[1].kind
            && dims.len() == 1
            && self.ty(&args[0]) == Some(Ty::I64)
            && self.ty(&dims[0]) == Some(Ty::I64)
        {
            let x = self.expr(r, &args[0])?;
            let n = self.expr(r, &dims[0])?;
            return Some(crate::Change::Fill(x, n));
        }
        let vs = rest.iter().map(|a| self.expr(r, a)).collect::<Option<Vec<_>>>()?;
        Some(match op {
            "put" => crate::Change::Put(vs[0], vs[1]),
            "push" => crate::Change::Push(vs[0]),
            _ => crate::Change::Concat(vs[0]),
        })
    }

    /// The IR types of the parts of the tuple a call of a user function
    /// gives, when it holds a value on the heap (one of numbers alone is
    /// kept in registers): 2 to 4 numbers, truth values, lists and records.
    fn call_parts(&self, e: &Expr) -> Option<Vec<Ty>> {
        let ExprKind::Call { callee, .. } = &e.kind else { return None };
        let ExprKind::Path(path) = &callee.kind else { return None };
        if path.len() == 1 && self.env.iter().any(|(n, ..)| *n == path[0]) {
            return None;
        }
        let Some(Resolved::Fn(f)) = self.p.lookup(self.module, path) else { return None };
        if !matches!(self.p.fns[f].kind, FnKind::User(_)) {
            return None;
        }
        let t = *self.spec.exprs.get(&id(e))?;
        crate::heap_tuple(self.p, t)
    }

    /// The callee of `e`, when it is a call worth lowering in place: a user
    /// function (not this one, at most 4 calls deep) whose body is one
    /// expression, and whose specialisation the code generator knows.
    fn inlinable(&mut self, e: &Expr) -> Option<(FnId, std::rc::Rc<Spec>)> {
        let ExprKind::Call { callee, args } = &e.kind else { return None };
        let ExprKind::Path(path) = &callee.kind else { return None };
        if self.inline_depth >= 4 || (path.len() == 1 && self.env.iter().any(|(n, ..)| *n == path[0])) {
            return None;
        }
        let Some(Resolved::Fn(f)) = self.p.lookup(self.module, path) else { return None };
        let FnKind::User(d) = &self.p.fns[f].kind else { return None };
        if f == self.fid || !d.body.stmts.is_empty() || d.body.tail.is_none() || d.params.len() != args.len() || returns(&d.body) {
            return None;
        }
        let key = self.spec.calls.get(&id(e))?.clone();
        let cs = self.hints.spec(&key)?;
        Some((f, cs))
    }

    /// The body of the helper `e` calls as a tree, its parameters the
    /// arguments (each evaluated once, here, as the call would).
    fn inline_tree(&mut self, r: &mut Region, e: &Expr) -> Option<Tree> {
        let (f, cs) = self.inlinable(e)?;
        let ExprKind::Call { args, .. } = &e.kind else { return None };
        let FnKind::User(d) = &self.p.fns[f].kind else { return None };
        let mut binds = Vec::new();
        for (k, (prm, a)) in d.params.iter().zip(args).enumerate() {
            let t = self.ty(a)?;
            // the callee specialised on exactly these types
            if Ty::of(self.p, *cs.params.get(k)?) != Some(t) {
                return None;
            }
            binds.push((prm.name.clone(), self.expr(r, a)?, t));
        }
        let mut names: Vec<String> = d.params.iter().map(|q| q.name.clone()).collect();
        d.body.bound_names(&mut names);
        // (its own context: what the old path compiles of the body, embedded
        // or a map's elements, is compiled with the callee's types)
        self.inlined.push((f, cs.clone()));
        let ctx = self.inlined.len() as u32;
        self.hints.enter(Some((f, cs.clone())));
        let saved = (
            std::mem::replace(&mut self.spec, cs),
            std::mem::replace(&mut self.module, self.p.fns[f].module),
            std::mem::replace(&mut self.env, binds),
            std::mem::replace(&mut self.local_names, names),
            std::mem::replace(&mut self.ctx, ctx),
            std::mem::take(&mut self.lazies),
        );
        self.inline_depth += 1;
        let body_mark = r.insts.len();
        let t = d.body.tail.as_deref().and_then(|tail| self.tree(r, tail));
        self.inline_depth -= 1;
        self.hints.enter(None);
        // what the body computes once is at the call, for debug information
        // (the callee's places are in its own file)
        fn at(r: &mut Region, span: mimic_syntax::Span) {
            for i in &mut r.insts {
                i.span = span;
                match &mut i.op {
                    Op::If { then, els, .. } => {
                        at(then, span);
                        at(els, span);
                    }
                    Op::Loop { done, step, .. } => {
                        if let Some(d) = done {
                            at(d, span);
                        }
                        at(step, span);
                    }
                    _ => {}
                }
            }
        }
        let mut body = Region { insts: r.insts.split_off(body_mark), result: None };
        at(&mut body, e.span);
        r.insts.append(&mut body.insts);
        (self.spec, self.module, self.env, self.local_names, self.ctx, self.lazies) = saved;
        t
    }

    /// `e`, an operand of an element-by-element computation: a number (the
    /// same for every element), or a list, computed element by element
    /// where it is `⍳`, an operator or a list the IR holds.
    /// The sized element type (f32, i32, u16, …) `lhs op rhs` computes in,
    /// as the checker joins their types (a list's element, or a number):
    /// None for i64 and f64.
    fn sized_join(&self, lhs: &Expr, rhs: &Expr) -> Option<mimic_check::types::El> {
        use mimic_check::types::Ty as C;
        let el_of = |t: C| match t {
            C::Arr(el, _) => (C::of_el(el), true),
            t => (t, false),
        };
        let (x, xl) = el_of(*self.spec.exprs.get(&id(lhs))?);
        let (y, yl) = el_of(*self.spec.exprs.get(&id(rhs))?);
        let joint = mimic_check::types::num_join(x, xl, y, yl);
        (joint == C::F32 || joint.int_k().is_some()).then(|| joint.el())
    }

    fn tree(&mut self, r: &mut Region, e: &Expr) -> Option<Tree> {
        let ty = self.ty(e)?;
        if matches!(ty, Ty::I64 | Ty::F64) || (sized_maps() && matches!(ty, Ty::Int(_) | Ty::F32)) {
            return Some(match &e.kind {
                // (written in the program: a constant inside the loop; one
                // of a sized type wrapped or rounded to it)
                ExprKind::Int(n) if ty == Ty::I64 => Tree::Int(*n),
                ExprKind::Int(n) if let Ty::Int(k) = ty => Tree::Int(k.wrap(*n)),
                ExprKind::Float(x) if ty == Ty::F64 => Tree::Float(*x),
                ExprKind::Float(x) if ty == Ty::F32 => Tree::Float(*x as f32 as f64),
                _ => Tree::Scalar(self.expr(r, e)?),
            });
        }
        if !elementwise_list(ty) {
            return None;
        }
        let Ty::List(mimic_check::types::Ty::Arr(el, _)) = ty else { return None };
        match &e.kind {
            ExprKind::Prim { prim: Prim::Iota, args } if args.len() == 1 && el == mimic_check::types::El::I64 && self.ty(&args[0])? == Ty::I64 => {
                Some(Tree::Iota(self.expr(r, &args[0])?))
            }
            ExprKind::Binary { op, lhs, rhs } if !matches!(op, BinOp::And | BinOp::Or) => {
                let a = self.tree(r, lhs)?;
                let b = self.tree(r, rhs)?;
                // an operation on a sized type (f32, u16, …): its operands
                // made that type, and its result where it is of that type,
                // as the engine's fused loops do (fuse.rs `Node::Narrow`)
                if let Some(el) = self.sized_join(lhs, rhs) {
                    let bin = Tree::Bin(*op, Box::new(Tree::Narrow(el, Box::new(a))), Box::new(Tree::Narrow(el, Box::new(b))));
                    let of_el = matches!(self.spec.exprs.get(&id(e)), Some(mimic_check::types::Ty::Arr(x, _)) if *x == el);
                    return Some(if of_el { Tree::Narrow(el, Box::new(bin)) } else { bin });
                }
                Some(Tree::Bin(*op, Box::new(a), Box::new(b)))
            }
            ExprKind::Unary { op, expr } => {
                let a = Tree::Un(*op, Box::new(self.tree(r, expr)?));
                Some(match self.spec.exprs.get(&id(e)) {
                    Some(mimic_check::types::Ty::Arr(el @ (mimic_check::types::El::F32 | mimic_check::types::El::I32 | mimic_check::types::El::Int(_)), _)) => Tree::Narrow(*el, Box::new(a)),
                    _ => a,
                })
            }
            // a small helper's body, inlined (else the call's list, below)
            ExprKind::Call { .. } if self.inlinable(e).is_some() => {
                let (mark, env_mark) = (r.insts.len(), self.env.len());
                match self.inline_tree(r, e) {
                    Some(t) => Some(t),
                    None => {
                        r.insts.truncate(mark);
                        self.env.truncate(env_mark);
                        Some(Tree::Leaf(self.direct(r, e)?, el))
                    }
                }
            }
            // `xs ¨ f` the old path computes element by element (a pure
            // `f` on numbers): built by its engine inside this loop
            ExprKind::Prim { prim: Prim::Each, .. } => {
                let scope: Vec<(String, Ty)> = self.env.iter().filter(|(_, v, _)| v.0 < LAZY).map(|(n, _, t)| (n.clone(), *t)).collect();
                let lazies: Vec<(String, *const Expr)> =
                    self.env.iter().filter(|(_, v, _)| v.0 >= LAZY).map(|(n, v, _)| (n.clone(), self.lazies[(v.0 - LAZY) as usize].expr)).collect();
                if !self.hints.fusible(e, &scope, &lazies) {
                    return None;
                }
                let (uses, lazies) = self.reads(e)?;
                Some(Tree::Ast { expr: e as *const Expr, uses, lazies, ctx: self.ctx })
            }
            // a lazy let: its computation here (read with the variables
            // as they were where it was bound), as the old path does where
            // it fuses one
            ExprKind::Path(p) if p.len() == 1 && self.env.iter().rev().find(|(n, ..)| *n == p[0]).is_some_and(|(_, v, _)| v.0 >= LAZY) => {
                let k = self.env.iter().rev().find(|(n, ..)| *n == p[0]).map(|(_, v, _)| (v.0 - LAZY) as usize)?;
                let z = &self.lazies[k];
                if z.sunk {
                    return None;
                }
                let (expr, uses, deps) = (z.expr, z.uses.clone(), z.deps.clone());
                let mark = self.env.len();
                self.env.extend(uses);
                for d in deps {
                    let t = self.lazies[d].ty;
                    self.env.push((self.lazies[d].name.clone(), Val(LAZY + d as u32), t));
                }
                // SAFETY: the syntax tree outlives the lowering
                let t = self.tree(r, unsafe { &*expr });
                self.env.truncate(mark);
                t
            }
            // a computation this tree cannot hold: not a list to read
            // either (lowering it as a value would come back here)
            ExprKind::Prim { prim: Prim::Iota, .. } | ExprKind::Binary { .. } => None,
            _ => Some(Tree::Leaf(self.direct(r, e)?, el)),
        }
    }

    /// `e` in the IR's own operations, never embedded (what a failed
    /// lowering emitted taken back).
    fn direct(&mut self, r: &mut Region, e: &Expr) -> Option<Val> {
        let (mark, env_mark) = (r.insts.len(), self.env.len());
        let v = self.lower(r, e);
        if v.is_none() {
            r.insts.truncate(mark);
            self.env.truncate(env_mark);
        }
        v
    }

    /// `e` kept whole for the old path, reading these variables.
    fn embed(&mut self, r: &mut Region, e: &Expr) -> Option<Val> {
        let v = self.embed_here(r, e);
        if v.is_none() && self.miss.is_none() && self.inline_depth == 0 {
            let what = match self.spec.exprs.get(&id(e)) {
                Some(t) => format!("of type `{}`", mimic_check::types::show(self.p, *t)),
                None => "of a type it does not know".into(),
            };
            self.miss = Some(format!("line {}:{}: an expression {what} it cannot take or embed", e.span.line, e.span.col));
        }
        v
    }

    fn embed_here(&mut self, r: &mut Region, e: &Expr) -> Option<Val> {
        // (one that never gives a value, `panic(…)` as a branch's last
        // expression: embedded as giving nothing, the block it ends left
        // there by the old path)
        // (only where the function would stay on the old path without:
        // embedded so, the `if` around it is the IR's and no longer one
        // expression the old path compiles whole, which `headers`' bit
        // syntax checks showed slower, 12-27%)
        let ty = match self.spec.exprs.get(&id(e)) {
            Some(mimic_check::types::Ty::Never) if NEVER.get() == 2 => Ty::Unit,
            Some(mimic_check::types::Ty::Never) => {
                NEVER.set(1);
                return None;
            }
            _ => self.ty(e)?,
        };
        self.embed_as(r, e, ty)
    }

    /// The record written out `e` made on the heap as `ty` (a record type
    /// whose fields are numbers, lists or records): a field given as a
    /// short list kept in registers (`[x]`) where the type declares a list
    /// of its numbers is put on the heap.
    fn record_on_heap(&mut self, r: &mut Region, e: &Expr, ty: Ty) -> Option<Val> {
        let ExprKind::Record { fields, .. } = &e.kind else { return None };
        let Ty::Rec(mimic_check::types::Ty::Obj(id)) = ty else { return None };
        let tid = mimic_check::types::obj_tid(id);
        let td = &self.p.types[tid];
        let mimic_syntax::ast::TypeKind::Record(fs) = &td.decl.kind else { return None };
        let mut vals: Vec<Option<Val>> = vec![None; fs.len()];
        for (n, x, _) in fields {
            let i = fs.iter().position(|(m, _, _)| m == n)?;
            if vals[i].is_some() {
                return None;
            }
            let want = Ty::of(self.p, crate::rec_field(self.p, id, i)?.1)?;
            let xt = self.ty(x)?;
            let v = if xt == want {
                self.expr(r, x)?
            } else if matches!((xt, want), (Ty::Agg(a), Ty::List(mimic_check::types::Ty::Arr(el, _))) if crate::short_list(a).is_some_and(|(k, _)| k == el && k != mimic_check::types::El::Bool)) {
                self.embed_as(r, x, want)?
            } else {
                return None;
            };
            vals[i] = Some(v);
        }
        let fields: Vec<Val> = vals.into_iter().collect::<Option<_>>()?;
        Some(self.emit(r, ty, Op::Record { tid, var: None, moves: vec![false; fields.len()], fields }, e.span))
    }

    /// `e` kept whole for the old path, its value converted to `ty` (a
    /// short list in registers put on the heap).
    /// `let name = value`, a text the old path keeps as a view: the view
    /// (an embedding giving [`Ty::View`]), its texts recorded, when every
    /// text it points into lives on ([`Self::view_stable`]).
    fn text_view_let(&mut self, r: &mut Region, value: &Expr) -> Option<Val> {
        if !self.view_stable(value, true) || self.takes_var(value) {
            return None;
        }
        let v = self.embed_as(r, value, Ty::View)?;
        let Op::Embed { uses, .. } = &r.insts.last()?.op else { return None };
        let srcs: Vec<(String, Val, Ty)> = uses.iter().filter(|u| u.2 != Ty::View).cloned().collect();
        self.view_src.insert(v.0, srcs);
        Some(v)
    }

    /// Whether the texts `e` (a text) points into live on: a constant, a
    /// view, a text this function holds (read again wherever the view is,
    /// so not released before), or a call over views or a slice of such
    /// texts; `top`: `e` itself the value bound (known to be such a call).
    fn view_stable(&mut self, e: &Expr, top: bool) -> bool {
        let text = Ty::List(mimic_check::types::Ty::Arr(mimic_check::types::El::Char, 0));
        match &e.kind {
            ExprKind::Str(_) => true,
            ExprKind::Path(p) if p.len() == 1 => match self.env.iter().rev().find(|(n, ..)| *n == p[0]) {
                Some((_, v, t)) => v.0 < LAZY && !self.counted.contains(v) && self.virt_named(&p[0]).is_none() && (*t == Ty::View || *t == text),
                None => false,
            },
            ExprKind::Call { args, .. } if top || self.hints.view_made(e) => args.iter().all(|a| {
                let at = self.spec.exprs.get(&id(a)).copied();
                at != Some(mimic_check::types::Ty::Arr(mimic_check::types::El::Char, 0)) || self.view_stable(a, false)
            }),
            _ => false,
        }
    }

    /// Whether `e` reads a variable bound to a text view.
    fn reads_view(&self, e: &Expr) -> bool {
        let mut found = false;
        e.walk(&mut |x| {
            if let ExprKind::Path(p) = &x.kind
                && p.len() == 1
                && self.env.iter().rev().find(|(n, ..)| *n == p[0]).is_some_and(|(_, _, t)| *t == Ty::View)
            {
                found = true;
            }
        });
        found
    }

    fn embed_as(&mut self, r: &mut Region, e: &Expr, ty: Ty) -> Option<Val> {
        self.embed_with(r, e, ty, &[])
    }

    /// [`Self::embed_as`], starting the calls `fork` (`e` the first) in
    /// parallel there, as the old path does ([`Op::Embed`]'s `fork`).
    fn embed_with(&mut self, r: &mut Region, e: &Expr, ty: Ty, fork: &[*const Expr]) -> Option<Val> {
        // (a lambda on its own is a function value: not an IR type anyway)
        if matches!(e.kind, ExprKind::Lambda { .. }) {
            return None;
        }
        // (a `return` in it: the old path would leave the function there,
        // past the releases of what the IR holds (a parameter taken over
        // leaked), and, in a body lowered in place, leave the caller)
        if has_stmt(e, &|s| matches!(s, Stmt::Return(..))) {
            self.why_not(format!("line {}:{}: a `return` inside an expression left to the old path", e.span.line, e.span.col));
            return None;
        }
        if self.takes_var(e) {
            self.bail = true;
            return None;
        }
        // (a view of bytes it reads: made a list for it, here)
        let env_mark = self.env.len();
        if !self.views.is_empty() {
            let mut inside = Vec::new();
            Block { stmts: vec![], tail: Some(Box::new(e.clone())), span: e.span }.bound_names(&mut inside);
            let mut seen: Vec<String> = Vec::new();
            let mut names: Vec<(String, usize)> = Vec::new();
            e.walk(&mut |x| {
                if let ExprKind::Path(p) = &x.kind
                    && p.len() == 1
                    && !inside.contains(&p[0])
                    && !seen.contains(&p[0])
                {
                    seen.push(p[0].clone());
                    if let Some(k) = self.view_of(x) {
                        names.push((p[0].clone(), k));
                    }
                }
            });
            for (n, k) in names {
                let v = self.view_made(r, k, e.span);
                let t = self.types[v.0 as usize];
                self.env.push((n, v, t));
            }
        }
        let read = self.reads(e);
        self.env.truncate(env_mark);
        let (mut uses, mut lazies) = read?;
        // (the other calls started here: what they read too)
        for &c in fork.iter().filter(|c| !std::ptr::eq(**c, e)) {
            // SAFETY: the syntax tree outlives the lowering
            let c = unsafe { &*c };
            if self.takes_var(c) {
                self.bail = true;
                return None;
            }
            let (us, ls) = self.reads(c)?;
            for u in us {
                if !uses.iter().any(|x| x.0 == u.0) {
                    uses.push(u);
                }
            }
            for l in ls {
                if !lazies.iter().any(|x| x.0 == l.0) {
                    lazies.push(l);
                }
            }
        }
        let moves = vec![false; uses.len()];
        let ctx = self.ctx;
        Some(self.emit(r, ty, Op::Embed { expr: e as *const Expr, uses, lazies, moves, ctx, fork: fork.to_vec() }, e.span))
    }

    /// `put(xs, i, x)` or `push(xs, x)` (the prelude's) of a list of i64
    /// and numbers, giving a list of i64: its name and arguments.
    /// `push(xs, x)` of a number onto a list of bytes, as a change of a
    /// record's field declared a list of bytes (the call itself is typed
    /// no more than a list: a number not a byte makes a list of i64, as on
    /// the old path, which the record then holds).
    fn byte_push<'e>(&self, e: &'e Expr) -> Option<(&'static str, &'e [Expr])> {
        let (op, args) = self.prelude_change(e)?;
        let bytes = Ty::List(mimic_check::types::Ty::Arr(mimic_check::types::El::U8, 0));
        (op == "push" && self.ty(&args[0])? == bytes && self.ty(&args[1])? == Ty::I64).then_some((op, args))
    }

    /// A call of the prelude's `sort`: it makes a new list, never changing
    /// the one it is given (so a record's field it reads is not taken over).
    fn sort_call(&self, e: &Expr) -> bool {
        let ExprKind::Call { callee, args } = &e.kind else { return false };
        let ExprKind::Path(path) = &callee.kind else { return false };
        if args.len() != 1 || path.len() == 1 && self.env.iter().any(|(n, ..)| *n == path[0]) {
            return false;
        }
        let Some(Resolved::Fn(f)) = self.p.lookup(self.module, path) else { return false };
        matches!(&self.p.fns[f].kind, FnKind::Extern { decl, .. } if decl.intrinsic && decl.name == "sort" && self.p.mods[self.p.fns[f].module].name == "prelude")
    }

    /// Whether the call `e` (its first argument a record's field) only reads
    /// that argument, never taking it over to change it in place: `sort`, a
    /// function of the runtime giving a number or a truth value
    /// (`starts_with(s.cur, …)`), a user function that does not take it over
    /// (`after(s.cur, …)`).
    fn reads_only(&mut self, e: &Expr) -> bool {
        if self.sort_call(e) {
            return true;
        }
        let ExprKind::Call { callee, args } = &e.kind else { return false };
        let ExprKind::Path(path) = &callee.kind else { return false };
        if path.len() == 1 && self.env.iter().any(|(n, ..)| *n == path[0]) {
            return false;
        }
        let Some(Resolved::Fn(f)) = self.p.lookup(self.module, path) else { return false };
        match &self.p.fns[f].kind {
            FnKind::Extern { .. } => self.prelude_change(e).is_none() && matches!(self.ty(e), Some(Ty::I64 | Ty::F64 | Ty::Bool | Ty::Int(_) | Ty::F32 | Ty::Cplx(_))),
            FnKind::User(_) => match self.spec.calls.get(&id(e)).cloned() {
                Some(key) => !args.is_empty() && !self.hints.takes(&key).first().copied().unwrap_or(true),
                None => false,
            },
            #[allow(unreachable_patterns)]
            _ => false,
        }
    }

    /// `put(xs, i, x)` or `push(xs, x)` of numbers on a record's field
    /// typed a short list of i64 (its length known: `stack: ⍳ 12 ¨ …`)
    /// that the record holds on the heap as a list of i64 (see the field
    /// check in `with`): a change of that list.
    fn short_change<'e>(&self, e: &'e Expr) -> Option<(&'static str, &'e [Expr])> {
        let (op, args) = self.prelude_change(e)?;
        let short_i64 = |t: Option<Ty>| matches!(t, Some(Ty::Agg(a)) if crate::short_list(a).is_some_and(|(el, _)| el == mimic_check::types::El::I64));
        (op != "concat" && short_i64(self.ty(&args[0])) && short_i64(self.ty(e)) && args[1..].iter().all(|a| self.ty(a) == Some(Ty::I64))).then_some((op, args))
    }

    fn list_change<'e>(&self, e: &'e Expr) -> Option<(&'static str, &'e [Expr])> {
        let (op, args) = self.prelude_change(e)?;
        let list = Ty::List(mimic_check::types::Ty::Arr(mimic_check::types::El::I64, 0));
        // a list of bytes: put and push of numbers (put stops the program
        // on one that is not a byte; push of one makes the list of i64, as
        // the runtime's push does on the old path)
        let bytes = Ty::List(mimic_check::types::Ty::Arr(mimic_check::types::El::U8, 0));
        // concat onto bytes giving bytes (the code generator's proven
        // bytes, `types::ByteSlots`): of bytes, of i64 or of a short list
        // of i64 (each number checked a byte where it is stored)
        if op == "concat" && self.ty(&args[0])? == bytes && self.ty(e)? == bytes {
            let ok = match self.ty(&args[1])? {
                Ty::List(mimic_check::types::Ty::Arr(mimic_check::types::El::U8 | mimic_check::types::El::I64, 0)) => true,
                Ty::Agg(a) => crate::short_list(a).is_some_and(|(el, _)| el == mimic_check::types::El::I64),
                _ => false,
            };
            return ok.then_some((op, args));
        }
        if op != "concat" && self.ty(&args[0])? == bytes && self.ty(e)? == bytes {
            return args[1..].iter().all(|a| matches!(self.ty(a), Some(Ty::I64 | Ty::Bool | Ty::Int(mimic_check::types::Ik::U8)))).then_some((op, args));
        }
        // a record or a row pushed onto a list of them (a list of lists
        // grown in a loop's state): the list keeps a reference of its own,
        // in place where it is held once. A row may be a short list kept
        // in registers (`[a, b]`), put on the heap as it is pushed
        if op == "push"
            && let Some(lt @ Ty::List(mimic_check::types::Ty::Arr(el @ (mimic_check::types::El::Obj(_) | mimic_check::types::El::Rows(_)), 0))) = self.ty(&args[0])
            && self.ty(e)? == lt
        {
            let et = Ty::of(self.p, mimic_check::types::Ty::of_el(el))?;
            let xt = self.ty(&args[1])?;
            let row_el = match el {
                mimic_check::types::El::Rows(r) => match mimic_check::types::rows_of(r) {
                    mimic_check::types::Ty::Arr(re, 0) => Some(re),
                    _ => None,
                },
                _ => None,
            };
            let short_row = matches!(xt, Ty::Agg(ct) if row_el.is_some() && crate::short_list(ct).map(|s| s.0) == row_el);
            let ok = (xt == et && (!matches!(et, Ty::Agg(_)) || matches!(el, mimic_check::types::El::Obj(_)))) || short_row;
            return ok.then_some((op, args));
        }
        // a list of f64: put and push of floats
        let floats = Ty::List(mimic_check::types::Ty::Arr(mimic_check::types::El::F64, 0));
        if op != "concat" && self.ty(&args[0])? == floats && self.ty(e)? == floats {
            let ok = match op {
                "put" => self.ty(&args[1]) == Some(Ty::I64) && self.ty(&args[2]) == Some(Ty::F64),
                _ => self.ty(&args[1]) == Some(Ty::F64),
            };
            return ok.then_some((op, args));
        }
        if self.ty(&args[0])? != list || self.ty(e)? != list {
            return None;
        }
        // (concat: another list of i64; put and push: numbers)
        let ok = if op == "concat" { self.ty(&args[1]).is_some_and(crate::i64_list) } else { args[1..].iter().all(|a| self.ty(a) == Some(Ty::I64)) };
        ok.then_some((op, args))
    }

    /// A `concat` the IR makes as one list ([`crate::Op::Join`]): not one
    /// that changes its first list in place (`list_change`), of a list of
    /// i64, whose pieces, through `concat`s within it, are lists of i64,
    /// takes and drops of them (`xs ↑ n`, `xs ↓ n`) and short lists of
    /// i64; with a take or drop, or a short list first (else a concat as
    /// any other is as good).
    fn join_pieces<'e>(&self, e: &'e Expr) -> Option<Vec<JoinPiece<'e>>> {
        // (one that changes its first list in place: only when that list
        // is itself made here by a join, as `concat(concat([a b], xs), ys)`:
        // the whole made at once, not grown twice)
        if let Some((_, args)) = self.list_change(e)
            && !matches!(self.prelude_change(&args[0]), Some(("concat", _)))
        {
            return None;
        }
        // (of bytes too: `concat`s of byte lists, as a binary is built of
        // them, made at once)
        let bytes = Ty::List(mimic_check::types::Ty::Arr(mimic_check::types::El::U8, 0));
        let list = if self.ty(e)? == bytes { bytes } else { Ty::List(mimic_check::types::Ty::Arr(mimic_check::types::El::I64, 0)) };
        if self.ty(e)? != list {
            return None;
        }
        fn walk<'e>(lw: &Lower<'_>, e: &'e Expr, list: Ty, top: bool, out: &mut Vec<JoinPiece<'e>>) -> Option<()> {
            if let Some(("concat", args)) = lw.prelude_change(e) {
                if lw.ty(e)? != list {
                    return None;
                }
                walk(lw, &args[0], list, false, out)?;
                return walk(lw, &args[1], list, false, out);
            }
            if top {
                return None;
            }
            // (bytes written out: `bytes::from([x, y])`, numbers of i64)
            if let ExprKind::Call { callee, args } = &e.kind
                && matches!(&callee.kind, ExprKind::Path(p) if p.len() == 2 && p[0] == "bytes" && p[1] == "from")
                && let [a] = args.as_slice()
                && let ExprKind::Array(xs) = &a.kind
                && !xs.is_empty()
                && xs.iter().all(|x| lw.ty(x) == Some(Ty::I64))
                && list == Ty::List(mimic_check::types::Ty::Arr(mimic_check::types::El::U8, 0))
            {
                out.push(JoinPiece::Nums(xs));
                return Some(());
            }
            match &e.kind {
                ExprKind::Prim { prim: p @ (Prim::Take | Prim::Drop), args } if args.len() == 2 && lw.ty(&args[0])? == list && lw.ty(&args[1])? == Ty::I64 => {
                    out.push(if *p == Prim::Take { JoinPiece::Take(&args[0], &args[1]) } else { JoinPiece::Drop(&args[0], &args[1]) });
                }
                _ if lw.ty(e)? == list => out.push(JoinPiece::Whole(e)),
                // (a list of i64 in a join of bytes: each number checked a
                // byte as it is copied, `concat(header, out)` of a header
                // written as numbers and bytes built in a loop)
                _ if list == Ty::List(mimic_check::types::Ty::Arr(mimic_check::types::El::U8, 0)) && lw.ty(e)? == Ty::List(mimic_check::types::Ty::Arr(mimic_check::types::El::I64, 0)) => out.push(JoinPiece::Whole(e)),
                _ => {
                    let Ty::Agg(t) = lw.ty(e)? else { return None };
                    let (mimic_check::types::El::I64, n) = crate::short_list(t)? else { return None };
                    out.push(JoinPiece::Short(e, n));
                }
            }
            Some(())
        }
        let mut out = Vec::new();
        walk(self, e, list, true, &mut out)?;
        if list == bytes {
            // (bytes: whole lists, bytes written out and short lists of
            // numbers, `concat(…, [0 0 1])`, each number checked a byte)
            return out.iter().all(|p| matches!(p, JoinPiece::Whole(_) | JoinPiece::Nums(_) | JoinPiece::Short(..))).then_some(out);
        }
        // (or a map among three pieces or more, `concat(concat(a, xs ¨ f),
        // b)`: its elements written into their place, fuse::into_joins; of
        // two, `concat(a, xs ¨ f)` grows `a` in place where it can)
        let map = |e: &Expr| matches!(&e.kind, ExprKind::Prim { prim: Prim::Each, .. });
        let worth = out.iter().any(|p| matches!(p, JoinPiece::Take(..) | JoinPiece::Drop(..)))
            || matches!(out.first(), Some(JoinPiece::Short(..)))
            || (out.len() > 2 && out.iter().any(|p| matches!(p, JoinPiece::Whole(x) if map(x))));
        worth.then_some(out)
    }

    /// The numbers of `e`, a short list of i64 kept in registers, as the
    /// pieces of a join (each read out of it).
    fn short_pieces(&mut self, r: &mut Region, e: &Expr) -> Option<Vec<crate::Piece>> {
        let Ty::Agg(t) = self.ty(e)? else { return None };
        // (of f64 too: a join of floats)
        let (el @ (mimic_check::types::El::I64 | mimic_check::types::El::F64), n) = crate::short_list(t)? else { return None };
        let nt = if el == mimic_check::types::El::F64 { Ty::F64 } else { Ty::I64 };
        let v = self.expr(r, e)?;
        Some((0..n).map(|k| crate::Piece::Num(self.emit(r, nt, Op::Get(v, k), e.span))).collect())
    }

    /// `e`, a short list of i64 kept in registers, made a list of type
    /// `lt` (`let mut xs = [k]`, grown later) whole: a join of its numbers.
    fn short_join(&mut self, r: &mut Region, e: &Expr, lt: Ty) -> Option<Val> {
        let el = match lt {
            Ty::List(mimic_check::types::Ty::Arr(el @ (mimic_check::types::El::I64 | mimic_check::types::El::F64), 0)) => el,
            _ => return None,
        };
        if self.short_numbers(e) != Some(el) {
            return None;
        }
        let (mark, env_mark) = (r.insts.len(), self.env.len());
        match self.short_pieces(r, e) {
            Some(ps) => Some(self.emit(r, lt, Op::Join(ps), e.span)),
            None => {
                r.insts.truncate(mark);
                self.env.truncate(env_mark);
                None
            }
        }
    }

    /// The element kind of `e`, a short list of i64 or f64 kept in registers.
    fn short_numbers(&self, e: &Expr) -> Option<mimic_check::types::El> {
        let Ty::Agg(t) = self.ty(e)? else { return None };
        match crate::short_list(t)? {
            (el @ (mimic_check::types::El::I64 | mimic_check::types::El::F64), _) => Some(el),
            _ => None,
        }
    }

    /// A call of the prelude's `put` (3 arguments), `push` or `concat` (2):
    /// its name and arguments, whatever their types.
    /// `flatten(⍳ n ¨ (k => …))` with the prelude's `flatten`, giving a list
    /// of i64 or f64, texts, records or lists, the function light (no loop of steps or recursion it
    /// reaches: those keep the parallel map; see the Call arm in `expr`).
    fn flatten_of_iota_map(&self, e: &Expr) -> bool {
        let ExprKind::Call { callee, args } = &e.kind else { return false };
        let ExprKind::Path(path) = &callee.kind else { return false };
        if args.len() != 1 || path.len() == 1 && self.env.iter().any(|(n, ..)| *n == path[0]) {
            return false;
        }
        let Some(Resolved::Fn(f)) = self.p.lookup(self.module, path) else { return false };
        let m = &self.p.mods[self.p.fns[f].module];
        if !matches!(self.p.fns[f].kind, FnKind::User(_)) || self.p.fns[f].name != "flatten" || m.name != "prelude" || m.package != "std" {
            return false;
        }
        let ExprKind::Prim { prim: Prim::Each, args: each } = &args[0].kind else { return false };
        use mimic_check::types::{El, Ty as T};
        each.len() == 2
            && matches!(&each[0].kind, ExprKind::Prim { prim: Prim::Iota, args: ia } if ia.len() == 1)
            && matches!(&each[1].kind, ExprKind::Lambda { params, body } if params.len() == 1 && !crate::heavy_body(self.p, self.module, body))
            && matches!(self.ty(e), Some(Ty::List(T::Arr(El::I64 | El::F64 | El::U8 | El::Str | El::Obj(_) | El::Rows(_), 0))))
    }

    /// `flatten(⍳ n ¨ (k => piece))` (see [`Self::flatten_of_iota_map`])
    /// giving a list of i64, each piece a list of i64 or a short one in
    /// registers: a counted loop whose state is the list, started empty,
    /// each step appending its piece (`concat`). The piece is then the IR's
    /// own computation: a call in it may be lowered in place, and a piece
    /// that is itself such a flatten appends straight into this list
    /// ([`crate::append`]). Nothing is emitted when the piece is not
    /// covered (the old path's flatten_iota_map, embedded, as before).
    fn flatten_loop(&mut self, r: &mut Region, e: &Expr) -> Option<Val> {
        use mimic_check::types::{El, Ty as T};
        let ExprKind::Call { args, .. } = &e.kind else { return None };
        let ExprKind::Prim { args: each, .. } = &args[0].kind else { return None };
        let ExprKind::Prim { args: ia, .. } = &each[0].kind else { return None };
        let ExprKind::Lambda { params, body } = &each[1].kind else { return None };
        // (of i64, or of bytes the code generator proved: each piece then
        // a list of bytes too)
        let list = self.ty(e)?;
        if !matches!(list, Ty::List(T::Arr(El::I64 | El::U8, 0))) || self.ty(&ia[0])? != Ty::I64 {
            return None;
        }
        if !self.ty(body).is_some_and(|t| list_piece(list, t)) {
            return None;
        }
        let (mark, env_mark, n_inl) = (r.insts.len(), self.env.len(), self.inlined.len());
        let bail = std::mem::replace(&mut self.bail, false);
        let out = self.flatten_loop_in(r, e, &ia[0], &params[0], body, list);
        if out.is_none() || self.bail {
            r.insts.truncate(mark);
            self.env.truncate(env_mark);
            self.inlined.truncate(n_inl);
            self.bail = bail;
            return None;
        }
        self.bail = bail;
        out
    }

    /// [`Self::flatten_loop`]'s loop, emitted in `r` (`n` the count, `k` the
    /// piece's parameter, `body` the piece).
    fn flatten_loop_in(&mut self, r: &mut Region, e: &Expr, n: &Expr, k: &str, body: &Expr, list: Ty) -> Option<Val> {
        let n = self.expr(r, n)?;
        // (as `⍳` itself: a negative count stops the program)
        let zero = self.emit(r, Ty::I64, Op::Int(0), e.span);
        let neg = self.emit(r, Ty::Bool, Op::Bin(BinOp::Lt, n, zero), e.span);
        self.emit(r, Ty::Unit, Op::Check(neg, "⍳ (iota) of a negative number"), e.span);
        let init = self.emit(r, list, Op::Join(Vec::new()), e.span);
        let var = Val(self.next);
        self.next += 1;
        self.types.push(list);
        let index = Val(self.next);
        self.next += 1;
        self.types.push(Ty::I64);
        let mut g = Region::default();
        self.env.push((k.to_string(), index, Ty::I64));
        let p = self.expr(&mut g, body);
        self.env.pop();
        let p = p?;
        if !list_piece(list, self.types[p.0 as usize]) || self.bail {
            return None;
        }
        let next = self.emit(&mut g, list, Op::Concat { list: var, value: p, moved: false }, e.span);
        g.result = Some(next);
        Some(self.emit(r, list, Op::Loop { init, var, count: Some(n), index: Some(index), done: None, step: g, moved: false, extra: Vec::new() }, e.span))
    }

    /// `bytes::from(xs)` (the standard library's), `xs` a list of i64
    /// computed element by element.
    fn bytes_from(&self, e: &Expr) -> bool {
        let ExprKind::Call { callee, args } = &e.kind else { return false };
        let ExprKind::Path(path) = &callee.kind else { return false };
        if args.len() != 1 || path.len() == 1 && self.env.iter().any(|(n, ..)| *n == path[0]) {
            return false;
        }
        let Some(Resolved::Fn(f)) = self.p.lookup(self.module, path) else { return false };
        let FnKind::Extern { decl, .. } = &self.p.fns[f].kind else { return false };
        let m = &self.p.mods[self.p.fns[f].module];
        use mimic_check::types::{El, Ty as T};
        decl.intrinsic
            && decl.name == "from"
            && m.name == "bytes"
            && m.package == "std"
            && matches!(self.ty(e), Some(Ty::List(T::Arr(El::U8, 0))))
            && matches!(self.ty(&args[0]), Some(Ty::List(T::Arr(El::I64, 0))))
            && matches!(&args[0].kind, ExprKind::Prim { prim: Prim::Iota | Prim::Each, .. } | ExprKind::Binary { .. } | ExprKind::Unary { .. })
    }

    fn prelude_change<'e>(&self, e: &'e Expr) -> Option<(&'static str, &'e [Expr])> {
        let ExprKind::Call { callee, args } = &e.kind else { return None };
        let ExprKind::Path(path) = &callee.kind else { return None };
        if path.len() == 1 && self.env.iter().any(|(n, ..)| *n == path[0]) {
            return None;
        }
        let Some(Resolved::Fn(f)) = self.p.lookup(self.module, path) else { return None };
        let FnKind::Extern { decl, .. } = &self.p.fns[f].kind else { return None };
        if !decl.intrinsic || self.p.mods[self.p.fns[f].module].name != "prelude" {
            return None;
        }
        let op = match (decl.name.as_str(), args.len()) {
            ("put", 3) => "put",
            ("push", 2) => "push",
            ("concat", 2) => "concat",
            _ => return None,
        };
        Some((op, args))
    }

    /// One branch of a field's new value (see the split in `with`): the
    /// field kept as it is (`k.next`), or changed from it (`push(k.next, w)`).
    #[allow(clippy::type_complexity)]
    fn branch_change<'e>(&self, base: &[String], n: &str, t: &'e Expr) -> Option<Option<Vec<(&'static str, &'e [Expr])>>> {
        if matches!(&t.kind, ExprKind::Field { base: fb, name: f } if f == n && matches!(&fb.kind, ExprKind::Path(q) if q == base)) {
            return Some(None);
        }
        self.change_chain(base, n, t).map(Some)
    }

    /// `x`, the new value of field `n` of the record `base` names, as
    /// changes of that field's old value (`push(put(s.v, i, x), y)`): each
    /// (name, the other arguments), innermost first.
    fn change_chain<'e>(&self, base: &[String], n: &str, x: &'e Expr) -> Option<Vec<(&'static str, &'e [Expr])>> {
        let mut chain = Vec::new();
        let mut cur = x;
        loop {
            let (op, args) = self.list_change(cur).or_else(|| self.byte_push(cur)).or_else(|| self.short_change(cur))?;
            chain.push((op, &args[1..]));
            match &args[0].kind {
                ExprKind::Field { base: fb, name } if name == n && matches!(&fb.kind, ExprKind::Path(q) if q == base) => break,
                _ => cur = &args[0],
            }
        }
        chain.reverse();
        Some(chain)
    }

    /// Whether the old path, compiling `e`, would take over a variable on
    /// the heap (and so change it in place where it is held once): the base
    /// of `{ x with … }`, an argument a user function takes over. (Not the
    /// list of `push`/`put`: the old path copies it anyway.) Embedded, it would only borrow it (the IR
    /// owns its values) and copy instead.
    fn takes_var(&mut self, e: &Expr) -> bool {
        let heap_var = |l: &Self, x: &Expr| matches!(&x.kind, ExprKind::Path(q) if q.len() == 1 && l.env.iter().rev().find(|(n, ..)| *n == q[0]).is_some_and(|(_, _, t)| matches!(t, Ty::List(_) | Ty::Rec(_))));
        let mut found = false;
        // (the calls inside a lambda: each call of it is handed a reference
        // of its own, the variable captured, never the IR's)
        let mut in_lambda: std::collections::HashSet<usize> = std::collections::HashSet::new();
        e.walk(&mut |x| {
            if let ExprKind::Lambda { body, .. } = &x.kind {
                body.walk(&mut |y| {
                    if matches!(y.kind, ExprKind::Call { .. }) {
                        in_lambda.insert(id(y));
                    }
                });
            }
        });
        // (each call passing one: its node, its callee, which arguments are such variables)
        let mut calls: Vec<(usize, Vec<String>, Vec<bool>)> = Vec::new();
        e.walk(&mut |x| match &x.kind {
            ExprKind::With { base, .. } if heap_var(self, base) => found = true,
            ExprKind::Call { callee, args } if !in_lambda.contains(&id(x)) && args.iter().any(|a| heap_var(self, a)) => {
                if let ExprKind::Path(path) = &callee.kind {
                    calls.push((id(x), path.clone(), args.iter().map(|a| heap_var(self, a)).collect()));
                }
            }
            _ => {}
        });
        if found {
            return true;
        }
        for (site, path, heap) in calls {
            let Some(Resolved::Fn(f)) = self.p.lookup(self.module, &path) else { continue };
            if let FnKind::User(_) = &self.p.fns[f].kind
                && let Some(key) = self.spec.calls.get(&site).cloned()
                && heap.iter().zip(self.hints.takes(&key)).any(|(h, t)| *h && t)
            {
                return true;
            }
        }
        false
    }

    /// The variables `e` reads, as the IR's values, and the lazy lets it
    /// reads (with those they read, in the order they were bound, and the
    /// variables they read): what the old path needs to compile `e` where
    /// it stands. None when it cannot be compiled from here.
    #[allow(clippy::type_complexity)]
    fn reads(&self, e: &Expr) -> Option<(Vec<(String, Val, Ty)>, Vec<(String, *const Expr)>)> {
        // the variables it reads: the IR's values for them (names it binds
        // itself are its own)
        let mut inside = Vec::new();
        Block { stmts: vec![], tail: Some(Box::new(e.clone())), span: e.span }.bound_names(&mut inside);
        let mut uses: Vec<(String, Val, Ty)> = Vec::new();
        let mut lazy_ks: Vec<usize> = Vec::new();
        let mut unknown = false;
        e.walk(&mut |x| {
            if let ExprKind::Path(p) = &x.kind
                && p.len() == 1
                && !inside.contains(&p[0])
                && !uses.iter().any(|(n, ..)| *n == p[0])
            {
                if self.virt_named(&p[0]).is_some() {
                    unknown = true;
                    return;
                }
                match self.env.iter().rev().find(|(n, ..)| *n == p[0]) {
                    Some((_, v, _)) if v.0 >= LAZY => lazy_ks.push((v.0 - LAZY) as usize),
                    // (a short list kept as its length and numbers: not a
                    // value the old path knows)
                    Some((_, v, _)) if self.counted.contains(v) => unknown = true,
                    Some((n, v, t)) => uses.push((n.clone(), *v, *t)),
                    // a name the function binds but the IR has no value
                    // for: cannot be read from here
                    None if self.local_names.contains(&p[0]) => unknown = true,
                    None => {}
                }
            }
            // an assignment inside changes a variable the IR holds as a value
            if let ExprKind::Block(b) | ExprKind::Unsafe(b) | ExprKind::If { then: b, .. } = &x.kind
                && b.stmts.iter().any(|s| matches!(s, Stmt::Assign { .. }))
            {
                unknown = true;
            }
        });
        // (a loop or a `break` inside: a loop's changes are the IR's)
        if unknown || has_stmt(e, &|s| matches!(s, Stmt::While { .. } | Stmt::Break(_))) {
            return None;
        }
        // (a view read: the texts it points into read too, so they live on)
        let srcs: Vec<(String, Val, Ty)> = uses.iter().filter(|u| u.2 == Ty::View).flat_map(|u| self.view_src.get(&u.1.0).cloned().unwrap_or_default()).collect();
        for x in srcs {
            if !uses.iter().any(|u| u.0 == x.0) {
                uses.push(x);
            }
        }
        // the lazy lets it reads, and those they read (in the order they
        // were bound), with the variables they read
        let mut all: Vec<usize> = Vec::new();
        while let Some(k) = lazy_ks.pop() {
            if !all.contains(&k) {
                all.push(k);
                lazy_ks.extend(self.lazies[k].deps.iter().copied());
            }
        }
        all.sort_unstable();
        let mut lazies = Vec::new();
        for k in all {
            let z = &self.lazies[k];
            for (n, v, t) in &z.uses {
                match uses.iter().find(|(u, ..)| u == n) {
                    // the same name for another value (rebound since): not here
                    Some((_, w, _)) if w != v => return None,
                    Some(_) => {}
                    None => uses.push((n.clone(), *v, *t)),
                }
            }
            lazies.push((z.name.clone(), z.expr));
        }
        Some((uses, lazies))
    }

    fn lower(&mut self, r: &mut Region, e: &Expr) -> Option<Val> {
        // (reading a text view: left to the old path whole, which reads it
        // as a view, `≢ v`, `slice(v, …)`, a call over views)
        if !self.view_src.is_empty() && self.reads_view(e) {
            return None;
        }
        // (a chain of calls over views, `num(after(s, "="))`: left to the
        // old path whole, which makes no text between them)
        if crate::text_views_on() && matches!(e.kind, ExprKind::Call { .. }) && self.hints.view_chain(e) {
            return None;
        }
        if let Some((t, tt)) = self.tail_tuple
            && std::ptr::eq(t, e)
            && self.ctx == 0
        {
            let ExprKind::Tuple(xs) = &e.kind else { return None };
            let mut fields = Vec::new();
            for x in xs {
                fields.push(self.expr(r, x)?);
            }
            let moves = vec![false; fields.len()];
            return Some(self.emit(r, Ty::Rec(tt), Op::Record { tid: usize::MAX, var: None, fields, moves }, e.span));
        }
        let ty = self.ty(e)?;
        match &e.kind {
            ExprKind::Int(n) if ty == Ty::I64 => Some(self.emit(r, ty, Op::Int(*n), e.span)),
            // (a number written next to a sized whole number: of its type)
            ExprKind::Int(n) if let Ty::Int(k) = ty => Some(self.emit(r, ty, Op::Int(k.wrap(*n)), e.span)),
            ExprKind::Float(x) if ty == Ty::F64 => Some(self.emit(r, ty, Op::Float(*x), e.span)),
            // (a number written next to an f32: of its type, rounded)
            ExprKind::Float(x) if ty == Ty::F32 => Some(self.emit(r, ty, Op::Float(*x as f32 as f64), e.span)),
            ExprKind::Int(n) if ty == Ty::F32 => Some(self.emit(r, ty, Op::Float(*n as f32 as f64), e.span)),
            ExprKind::Bool(b) if ty == Ty::Bool => Some(self.emit(r, ty, Op::Bool(*b), e.span)),
            // a variant without fields (`Add`)
            ExprKind::Path(_) if let Some(var) = self.variant_named(e, ty) => self.make_variant(r, e, var, &[], ty),
            // the state of a loop kept as its parts, whole: a tuple of them
            ExprKind::Path(_) if let Some(k) = self.virt_of(e) => {
                let ps = self.virt[k].parts.clone()?;
                if ty != Ty::Rec(self.virt[k].tt) {
                    return None;
                }
                let moves = vec![false; ps.len()];
                Some(self.emit(r, ty, Op::Record { tid: usize::MAX, var: None, fields: ps, moves }, e.span))
            }
            // a view of bytes read whole: its bytes made a list here
            ExprKind::Path(_) if let Some(k) = self.view_of(e) => {
                let v = self.view_made(r, k, e.span);
                (self.types[v.0 as usize] == ty).then_some(v)
            }
            // a slice of a view read whole: those bytes made a list
            _ if crate::views::slice_parts(e).is_some_and(|(x, ..)| self.view_of(x).is_some()) => {
                let (b, off, len) = self.view_parts(r, e)?;
                let t = self.types[b.0 as usize];
                (t == ty).then(|| self.emit(r, t, Op::Join(vec![crate::Piece::Part(b, off, len)]), e.span))
            }
            ExprKind::Path(path) if path.len() == 1 => {
                let (_, v, t) = self.env.iter().rev().find(|(n, ..)| *n == path[0])?.clone();
                // a short list of a length known only when running, read
                // other than appended: made a list of its own here
                if self.counted.contains(&v) {
                    return (ty == Ty::List(mimic_check::types::Ty::Arr(mimic_check::types::El::I64, 0))).then(|| self.counted_list(r, v, e.span)).flatten();
                }
                // (a lazy let has no value: what reads it is embedded)
                (t == ty && v.0 < LAZY).then_some(v)
            }
            ExprKind::Block(b) => self.block(r, b),
            ExprKind::Binary { op: op @ (BinOp::And | BinOp::Or), lhs, rhs } => {
                if ty != Ty::Bool || self.ty(lhs)? != Ty::Bool || self.ty(rhs)? != Ty::Bool {
                    return None;
                }
                // the right side only when the left does not decide
                let a = self.expr(r, lhs)?;
                let mut more = Region::default();
                let b = self.expr(&mut more, rhs)?;
                more.result = Some(b);
                let mut decided = Region::default();
                let c = self.emit(&mut decided, Ty::Bool, Op::Bool(*op == BinOp::Or), e.span);
                decided.result = Some(c);
                let (then, els) = if *op == BinOp::And { (more, decided) } else { (decided, more) };
                Some(self.emit(r, Ty::Bool, Op::If { cond: a, then, els }, e.span))
            }
            // a list computed element by element (`⍳ n % k × 2`, `xs + ys`,
            // `-xs`, `xs ¨ f`): one map, the whole expression one loop
            ExprKind::Prim { prim: Prim::Iota | Prim::Each, .. } | ExprKind::Binary { .. } | ExprKind::Unary { .. } if elementwise_list(ty) => {
                let t = self.tree(r, e)?;
                if matches!(t, Tree::Leaf(..)) {
                    return None;
                }
                Some(self.emit(r, ty, Op::Map(t), e.span))
            }
            // a small helper giving a list element by element: its body
            // here, a map the fusion pass can move into what reads it
            ExprKind::Call { .. } if elementwise_list(ty) && self.inlinable(e).is_some() => {
                let (mark, env_mark) = (r.insts.len(), self.env.len());
                match self.inline_tree(r, e) {
                    Some(t) if !matches!(t, Tree::Leaf(..)) => Some(self.emit(r, ty, Op::Map(t), e.span)),
                    // (not a computation after all: the call as it is)
                    _ => {
                        r.insts.truncate(mark);
                        self.env.truncate(env_mark);
                        self.call(r, e, ty)
                    }
                }
            }
            // (operators on single values: on lists, above)
            ExprKind::Binary { op, lhs, rhs } => {
                if !scalar(ty) || !scalar(self.ty(lhs)?) || !scalar(self.ty(rhs)?) {
                    return None;
                }
                let a = self.expr(r, lhs)?;
                let b = self.expr(r, rhs)?;
                Some(self.emit(r, ty, Op::Bin(*op, a, b), e.span))
            }
            ExprKind::Unary { op, expr } => {
                // (a complex number's negation: the old path's, embedded)
                if !scalar(ty) || !scalar(self.ty(expr)?) || matches!(ty, Ty::Cplx(_)) {
                    return None;
                }
                let a = self.expr(r, expr)?;
                Some(self.emit(r, ty, Op::Un(*op, a), e.span))
            }
            // a record on the heap: its fields' values, each of the type its
            // field declares, in declaration order
            ExprKind::Record { fields, .. } if matches!(ty, Ty::Rec(_)) => {
                let Ty::Rec(mimic_check::types::Ty::Obj(id)) = ty else { return None };
                let tid = mimic_check::types::obj_tid(id);
                let td = &self.p.types[tid];
                let mimic_syntax::ast::TypeKind::Record(fs) = &td.decl.kind else { return None };
                let mut vals: Vec<Option<Val>> = vec![None; fs.len()];
                for (n, x, _) in fields {
                    let i = fs.iter().position(|(m, _, _)| m == n)?;
                    let want = Ty::of(self.p, crate::rec_field(self.p, id, i)?.1)?;
                    let v = self.expr(r, x)?;
                    if self.types[v.0 as usize] != want {
                        return None;
                    }
                    vals[i] = Some(v);
                }
                let fields: Vec<Val> = vals.into_iter().collect::<Option<_>>()?;
                Some(self.emit(r, ty, Op::Record { tid, var: None, moves: vec![false; fields.len()], fields }, e.span))
            }
            // a tuple on the heap, from its parts
            ExprKind::Tuple(xs) if matches!(ty, Ty::Rec(mimic_check::types::Ty::Tup(_))) => {
                let Ty::Rec(t) = ty else { return None };
                let ps = crate::heap_tuple(self.p, t)?;
                if ps.len() != xs.len() {
                    return None;
                }
                let mut fields = Vec::new();
                for (x, pt) in xs.iter().zip(&ps) {
                    let v = self.expr(r, x)?;
                    if self.types[v.0 as usize] != *pt {
                        return None;
                    }
                    fields.push(v);
                }
                Some(self.emit(r, ty, Op::Record { tid: usize::MAX, var: None, moves: vec![false; fields.len()], fields }, e.span))
            }
            // `s.k` of a loop's state kept as its parts
            ExprKind::Field { base, name } if let Some(v) = self.virt_of(base) => {
                let k: usize = name.parse().ok()?;
                if *self.virt[v].tys.get(k)? != ty {
                    return None;
                }
                self.virt_part(r, v, k, e.span)
            }
            // `s.k` of a tuple on the heap
            ExprKind::Field { base, name } if matches!(self.ty(base)?, Ty::Rec(mimic_check::types::Ty::Tup(_))) => {
                let Ty::Rec(t) = self.ty(base)? else { return None };
                let ps = crate::heap_tuple(self.p, t)?;
                let k: usize = name.parse().ok()?;
                if *ps.get(k)? != ty {
                    return None;
                }
                let b = self.expr(r, base)?;
                Some(self.emit(r, ty, Op::Field { base: b, tid: usize::MAX, var: None, k: k as u32, borrow: false, take: false }, e.span))
            }
            // a field of a record on the heap, of the type it declares
            ExprKind::Field { base, name } if matches!(self.ty(base)?, Ty::Rec(_)) => {
                let Ty::Rec(mimic_check::types::Ty::Obj(id)) = self.ty(base)? else { return None };
                let tid = mimic_check::types::obj_tid(id);
                let td = &self.p.types[tid];
                let mimic_syntax::ast::TypeKind::Record(fs) = &td.decl.kind else { return None };
                let k = fs.iter().position(|(m, _, _)| m == name)?;
                if Ty::of(self.p, crate::rec_field(self.p, id, k)?.1)? != ty {
                    return None;
                }
                let b = self.expr(r, base)?;
                Some(self.emit(r, ty, Op::Field { base: b, tid, var: None, k: k as u32, borrow: false, take: false }, e.span))
            }
            // `{ r with f: x, … }` of a record on the heap, each new value of
            // the type its field declares. A list of i64 changed from its own
            // old value by `put`/`push` (`{ s with v: put(s.v, i, x) }`) is a
            // change: taken out of the record and changed in place. Any other
            // field value changing a field of the base: the old path's.
            ExprKind::With { base, fields } if matches!(ty, Ty::Rec(_)) && self.ty(base)? == ty => {
                let Ty::Rec(mimic_check::types::Ty::Obj(id)) = ty else { return None };
                let tid = mimic_check::types::obj_tid(id);
                let td = &self.p.types[tid];
                let mimic_syntax::ast::TypeKind::Record(fs) = &td.decl.kind else { return None };
                let bp = match &base.kind {
                    ExprKind::Path(bp) => Some(bp.clone()),
                    _ => None,
                };
                // the new values first (they may read the base), then the base
                let mut news = Vec::new();
                let mut changes = Vec::new();
                // a field changed in one branch and kept in the other: split
                #[allow(clippy::type_complexity)]
                let mut split: Option<(usize, &Expr, Option<Vec<(&'static str, &[Expr])>>, Option<Vec<(&'static str, &[Expr])>>)> = None;
                for (n, x, _) in fields {
                    let k = fs.iter().position(|(m, _, _)| m == n)?;
                    // (a change of a field the record holds as a list of
                    // i64 or of bytes: a short list's changes are its)
                    let int_field = Ty::of(self.p, crate::rec_field(self.p, id, k)?.1).is_some_and(crate::int_list);
                    // `next: if d == 0 { push(k.next, w) } else { k.next }`:
                    // two updates, one changing the field in place and one
                    // keeping it, chosen by the condition (each branch's own
                    // values computed in that branch only)
                    if split.is_none()
                        && int_field
                        && let Some(bp) = &bp
                        && let ExprKind::If { cond, then, els: Some(els) } = &x.kind
                        && then.stmts.is_empty()
                        && let Some(tt) = then.tail.as_deref()
                        && let ExprKind::Block(eb) = &els.kind
                        && eb.stmts.is_empty()
                        && let Some(et) = eb.tail.as_deref()
                        && let (Some(a), Some(b)) = (self.branch_change(bp, n, tt), self.branch_change(bp, n, et))
                        && (a.is_some() || b.is_some())
                    {
                        split = Some((k, cond.as_ref(), a, b));
                        continue;
                    }
                    if int_field
                        && let Some(bp) = &bp
                        && let Some(chain) = self.change_chain(bp, n, x)
                    {
                        let mut cs = Vec::new();
                        for (op, rest) in chain {
                            cs.extend(self.change(r, op, rest)?);
                        }
                        changes.push((k as u32, cs));
                        continue;
                    }
                    if let Some(bp) = &bp {
                        let mut calls = Vec::new();
                        x.walk(&mut |y| {
                            if let ExprKind::Call { args, .. } = &y.kind
                                && let Some(ExprKind::Field { base: fb, .. }) = args.first().map(|a| &a.kind)
                                && matches!(&fb.kind, ExprKind::Path(q) if q == bp)
                            {
                                calls.push(y as *const Expr);
                            }
                        });
                        // SAFETY: the syntax tree outlives the lowering
                        let changes_field = calls.into_iter().any(|y| !self.reads_only(unsafe { &*y }));
                        if changes_field {
                            return None;
                        }
                    }
                    let want = Ty::of(self.p, crate::rec_field(self.p, id, k)?.1)?;
                    // `next: []`: an empty list of the field's type (the
                    // literal alone says nothing of its elements)
                    if matches!(&x.kind, ExprKind::Array(xs) if xs.is_empty()) && matches!(want, Ty::List(_)) && self.ty(x).is_none_or(|t| t == want) {
                        news.push((k as u32, self.embed_as(r, x, want)?));
                        continue;
                    }
                    let v = self.expr(r, x)?;
                    if self.types[v.0 as usize] != want {
                        return None;
                    }
                    news.push((k as u32, v));
                }
                if let Some((k, cond, a, other)) = split {
                    if self.ty(cond)? != Ty::Bool {
                        return None;
                    }
                    let c = self.expr(r, cond)?;
                    let b = self.expr(r, base)?;
                    let mut regions = Vec::new();
                    for chain in [a, other] {
                        let mut g = Region::default();
                        let mut ch = changes.clone();
                        if let Some(chain) = chain {
                            let mut cs = Vec::new();
                            for (op, rest) in chain {
                                cs.extend(self.change(&mut g, op, rest)?);
                            }
                            ch.push((k as u32, cs));
                        }
                        let v = self.emit(&mut g, ty, Op::With { base: b, tid, var: None, moves: vec![false; news.len()], fields: news.clone(), moved: false, changes: ch }, e.span);
                        g.result = Some(v);
                        regions.push(g);
                    }
                    let els = regions.pop()?;
                    let then = regions.pop()?;
                    return Some(self.emit(r, ty, Op::If { cond: c, then, els }, e.span));
                }
                let b = self.expr(r, base)?;
                Some(self.emit(r, ty, Op::With { base: b, tid, var: None, moves: vec![false; news.len()], fields: news, moved: false, changes }, e.span))
            }
            // ≢ v and v[i] of a slice read in place (see view_let)
            ExprKind::Prim { prim: Prim::Len, args } if args.len() == 1 && self.view_of(&args[0]).is_some() => {
                let k = self.view_of(&args[0])?;
                Some(self.views[k].len)
            }
            ExprKind::Index { base, index } if self.view_of(base).is_some() && !is_range(index) => {
                let k = self.view_of(base)?;
                let (b, off, len, el) = (self.views[k].base, self.views[k].off, self.views[k].len, self.views[k].el);
                if self.ty(index)? != Ty::I64 || Some(ty) != self.el_read(el) {
                    return None;
                }
                let i = self.expr(r, index)?;
                let zero = self.emit(r, Ty::I64, Op::Int(0), e.span);
                let below = self.emit(r, Ty::Bool, Op::Bin(BinOp::Lt, i, zero), e.span);
                let above = self.emit(r, Ty::Bool, Op::Bin(BinOp::Ge, i, len), e.span);
                let bad = self.emit(r, Ty::Bool, Op::Bin(BinOp::Or, below, above), e.span);
                self.emit(r, Ty::Unit, Op::Check(bad, view_bounds(b, &self.types)), e.span);
                let at = self.emit(r, Ty::I64, Op::Bin(BinOp::Add, off, i), e.span);
                Some(self.emit(r, ty, Op::Index(b, at, el, false), e.span))
            }
            // ≢ xs of a list (an array expression the old path computes
            // fused, without building it: embedded whole)
            ExprKind::Prim { prim: Prim::Len, args } if args.len() == 1 && ty == Ty::I64 && matches!(self.ty(&args[0])?, Ty::List(t) if !matches!(t, mimic_check::types::Ty::Shaped(..))) => {
                let v = self.direct(r, &args[0])?;
                Some(self.emit(r, ty, Op::Len(v), e.span))
            }
            // +/ ×/ ⌈/ ⌊/ of a list of numbers the IR holds or computes
            // element by element: one loop (of anything else, such as a
            // map with a function: embedded whole, fused by the old path)
            ExprKind::Prim { prim: p @ (Prim::Sum | Prim::Product | Prim::Maximum | Prim::Minimum), args } if args.len() == 1 => {
                let Ty::List(mimic_check::types::Ty::Arr(el @ (mimic_check::types::El::I64 | mimic_check::types::El::F64), _)) = self.ty(&args[0])? else { return None };
                let want = if el == mimic_check::types::El::F64 { Ty::F64 } else { Ty::I64 };
                if ty != want {
                    return None;
                }
                let t = self.tree(r, &args[0])?;
                Some(self.emit(r, ty, Op::Reduce(*p, t, el), e.span))
            }
            // xs[i] of a short list of numbers kept in registers (a machine's
            // tape in a record): the element, checked, without the list ever
            // being built on the heap
            ExprKind::Index { base, index } if self.short_numbers(base).is_some() => {
                let el = self.short_numbers(base)?;
                if ty != Ty::of_el_ir(el) || self.ty(index)? != Ty::I64 {
                    return None;
                }
                let b = self.expr(r, base)?;
                let i = self.expr(r, index)?;
                Some(self.emit(r, ty, Op::GetAt(b, i), e.span))
            }
            // put(xs, i, x) of such a list, a list of the same kind and length
            ExprKind::Call { .. } if self.prelude_change(e).is_some_and(|(op, args)| op == "put" && self.short_numbers(&args[0]).is_some()) => {
                let (_, args) = self.prelude_change(e)?;
                let el = self.short_numbers(&args[0])?;
                if self.ty(&args[0])? != ty || self.ty(&args[1])? != Ty::I64 || self.ty(&args[2])? != Ty::of_el_ir(el) {
                    return None;
                }
                let b = self.expr(r, &args[0])?;
                let i = self.expr(r, &args[1])?;
                let x = self.expr(r, &args[2])?;
                Some(self.emit(r, ty, Op::SetAt(b, i, x), e.span))
            }
            // xs[i] of a list: a number of its kind
            ExprKind::Index { base, index } if matches!(self.ty(base)?, Ty::List(_)) => {
                let Ty::List(mimic_check::types::Ty::Arr(el, _)) = self.ty(base)? else { return None };
                let want = self.el_read(el)?;
                // (a record kept in registers, read out of its list: only
                // a plain record)
                if matches!(want, Ty::Agg(_)) && !matches!(el, mimic_check::types::El::Obj(_)) {
                    return None;
                }
                if ty != want || self.ty(index)? != Ty::I64 {
                    return None;
                }
                let b = self.expr(r, base)?;
                let i = self.expr(r, index)?;
                Some(self.emit(r, ty, Op::Index(b, i, el, false), e.span))
            }
            // push onto a short list of i64 kept in registers (`push([a, b],
            // c)`): one list made whole of its numbers and the new one
            // (of f64 too: `push([x, y], z)`)
            ExprKind::Call { .. }
                if let Some(el @ (mimic_check::types::El::I64 | mimic_check::types::El::F64)) = match ty {
                    Ty::List(mimic_check::types::Ty::Arr(el, 0)) => Some(el),
                    _ => None,
                } && self.prelude_change(e).is_some_and(|(op, args)| op == "push" && args.len() == 2 && self.short_numbers(&args[0]) == Some(el) && self.ty(&args[1]) == Ty::of(self.p, mimic_check::types::Ty::of_el(el))) =>
            {
                let (_, args) = self.prelude_change(e)?;
                let mut ps = self.short_pieces(r, &args[0])?;
                ps.push(crate::Piece::Num(self.expr(r, &args[1])?));
                Some(self.emit(r, ty, Op::Join(ps), e.span))
            }
            // put/push/concat of a list of i64: in place where the IR owns the list
            // at its last use (own), else on a copy
            ExprKind::Call { .. } if self.list_change(e).is_some() && self.join_pieces(e).is_none() => {
                let (op, args) = self.list_change(e)?;
                let list = self.expr(r, &args[0])?;
                let a = self.expr(r, &args[1])?;
                let o = match op {
                    "put" => {
                        let x = self.expr(r, &args[2])?;
                        Op::Put { list, index: a, value: x, moved: false }
                    }
                    "push" => Op::Push { list, value: a, moved: false },
                    _ => Op::Concat { list, value: a, moved: false },
                };
                Some(self.emit(r, ty, o, e.span))
            }
            // concats of lists of i64, their takes and drops and short
            // lists: one list made at its whole length (Op::Join)
            ExprKind::Call { .. } if self.join_pieces(e).is_some() => {
                let mut ps = Vec::new();
                for p in self.join_pieces(e)? {
                    match p {
                        JoinPiece::Whole(x) => ps.push(crate::Piece::Whole(self.expr(r, x)?)),
                        JoinPiece::Take(x, n) => {
                            let l = self.expr(r, x)?;
                            ps.push(crate::Piece::Take(l, self.expr(r, n)?));
                        }
                        JoinPiece::Drop(x, n) => {
                            let l = self.expr(r, x)?;
                            ps.push(crate::Piece::Drop(l, self.expr(r, n)?));
                        }
                        JoinPiece::Short(x, n) => {
                            let v = self.expr(r, x)?;
                            for k in 0..n {
                                ps.push(crate::Piece::Num(self.emit(r, Ty::I64, Op::Get(v, k), x.span)));
                            }
                        }
                        JoinPiece::Nums(xs) => {
                            for x in xs {
                                ps.push(crate::Piece::Num(self.expr(r, x)?));
                            }
                        }
                    }
                }
                Some(self.emit(r, ty, Op::Join(ps), e.span))
            }
            // `flatten(⍳ n ¨ (k => …list…))`: embedded whole, so the old
            // path appends each list as it is made (its flatten_iota_map),
            // where the map's list of lists was made here and flattened
            ExprKind::Call { .. } if self.flatten_of_iota_map(e) => match self.flatten_loop(r, e) {
                Some(v) => Some(v),
                None => self.embed(r, e),
            },
            // `bytes::from(⍳ 64 ¨ (j => …))`: the map's loop writes the
            // bytes, each checked (0 … 255), no list of i64 in between; the
            // computation's values stay the IR's (embedded, the old path
            // made the map's function boxed: chacha20's blocks 6× slower)
            ExprKind::Call { args, .. } if self.bytes_from(e) => {
                let t = self.tree(r, &args[0])?;
                if matches!(t, Tree::Leaf(..)) {
                    return None;
                }
                Some(self.emit(r, ty, Op::Map(t), e.span))
            }
            ExprKind::Call { callee, args } if let Some(var) = self.variant_named(callee, ty) => self.make_variant(r, e, var, args, ty),
            ExprKind::Call { .. } => self.call(r, e, ty),
            // `match (a, b) { (p, q) => … }` of a tuple written out, not kept
            // in registers (texts): its parts tested one by one, no tuple made
            ExprKind::Match { scrut, arms } if matches!(&scrut.kind, ExprKind::Tuple(xs) if xs.len() >= 2) && !matches!(self.ty(scrut), Some(Ty::Agg(_))) => self.match_parts(r, e, scrut, arms, ty),
            // (on a number, a truth value or a value in registers: below)
            ExprKind::Match { scrut, arms } if !matches!(self.ty(scrut), Some(Ty::I64 | Ty::F64 | Ty::Bool | Ty::Int(_) | Ty::F32 | Ty::Agg(_))) && !self.ty(scrut).is_some_and(|t| self.own_union_ty(t) || is_text(t)) => self.match_ok(r, e, scrut, arms, ty),
            // `if has(m, k) { m[k] } else { d }` on a map: kept whole for the
            // old path, which looks the key up once
            ExprKind::If { cond, then, els: Some(els) } if has_then_index(cond, then, els).is_some_and(|m| matches!(self.spec.exprs.get(&id(m)), Some(mimic_check::types::Ty::Map(_)))) => self.embed(r, e),
            ExprKind::If { cond, then, els } => {
                let top = self.at_top(e);
                if self.ty(cond)? != Ty::Bool {
                    return None;
                }
                // one branch stops the program (`panic(…)`): the test and
                // that branch first, then the other branch here
                if ty != Ty::Unit
                    && crate::stop_branches()
                    && let Some(x) = els
                {
                    let (mark, env_mark) = (r.insts.len(), self.env.len());
                    if let Some(v) = self.if_stops(r, cond, then, x, top, e.span)
                        && self.types[v.0 as usize] == ty
                    {
                        return Some(v);
                    }
                    r.insts.truncate(mark);
                    self.env.truncate(env_mark);
                }
                // `if has(m, k) { … m[k] … }`: k looked up once, its entry
                // read where the branch reads `m[k]`
                let found = self.map_find(r, cond, then, e.span);
                let c = match found {
                    Some((c, _)) => c,
                    None => self.expr(r, cond)?,
                };
                let mut t = Region::default();
                self.top = top;
                let n_found = self.found.len();
                if let Some((_, f)) = found {
                    self.found.push(f);
                }
                let tv = self.block(&mut t, then);
                self.found.truncate(n_found);
                self.top = false;
                let tv = tv?;
                let mut f = Region::default();
                let fv = match els {
                    Some(x) => self.branch(&mut f, x, top)?,
                    None if ty == Ty::Unit => self.emit(&mut f, Ty::Unit, Op::Unit, e.span),
                    None => return None,
                };
                // (a record in registers, of a shape the other branch's
                // does not have: put on the heap as the `if` gives it)
                let tv = if self.regs_to_rec(self.types[tv.0 as usize], ty) { self.rec_of_regs(&mut t, tv, ty, then.span)? } else { tv };
                let fv = if self.regs_to_rec(self.types[fv.0 as usize], ty) { self.rec_of_regs(&mut f, fv, ty, e.span)? } else { fv };
                // both branches yield the `if`'s own type
                if ty != Ty::Unit && (self.types[tv.0 as usize] != ty || self.types[fv.0 as usize] != ty) {
                    return None;
                }
                t.result = Some(tv);
                f.result = Some(fv);
                Some(self.emit(r, ty, Op::If { cond: c, then: t, els: f }, e.span))
            }
            // x ▷ evolve(n, s => …), x ▷ settle(s => …, s => …): a loop whose
            // state keeps x's type (the step's lambda typed state → state)
            ExprKind::Prim { prim: prim @ (Prim::Evolve | Prim::Settle), args } if args.len() == 3 => {
                let evolve = *prim == Prim::Evolve;
                let (step, done) = if evolve { (&args[2], None) } else { (&args[1], Some(&args[2])) };
                // (a state on the heap: owned by the loop, see own.rs)
                let it = self.ty(&args[0])?;
                // a start kept in registers, a short list, of a state that
                // grows on the heap (`first ▷ evolve(48, w => push(w, …))`,
                // sha256's schedule): the start put on the heap once
                let grows = it != ty
                    && matches!((it, ty), (Ty::Agg(a), Ty::List(mimic_check::types::Ty::Arr(el, _))) if crate::short_list(a).is_some_and(|(e, _)| e == el && e != mimic_check::types::El::Bool));
                // a record written out whose short lists grow in the loop
                // (`Row { j: 1, cur: [x] } ▷ settle(s => { s with cur:
                // push(s.cur, …) }, …)`): made on the heap, field by field
                let rec_start = it != ty
                    && !grows
                    && matches!(args[0].kind, ExprKind::Record { .. })
                    && matches!((it, ty), (Ty::Agg(mimic_check::types::Ty::Obj(a)), Ty::Rec(mimic_check::types::Ty::Obj(b))) if mimic_check::types::obj_tid(a) == b as usize);
                if (it != ty && !grows && !rec_start) || !self.lambda_is(step, ty, ty) || !done.is_none_or(|d| self.lambda_is(d, ty, Ty::Bool)) {
                    return None;
                }
                // a tuple on the heap: kept as its parts if it can be
                if it == ty && matches!(ty, Ty::Rec(mimic_check::types::Ty::Tup(_))) && crate::parts_states() {
                    // (everything the attempt may have added taken back: the
                    // code generator's hints are questions, their `enter`s
                    // paired inside `inline_call`)
                    let marks = (r.insts.len(), self.env.len(), self.inlined.len(), self.miss.clone(), self.bail, self.lazies.len(), self.virt.len(), self.in_step);
                    if let Some(v) = self.parts_loop(r, e, args, evolve, ty) {
                        return Some(v);
                    }
                    r.insts.truncate(marks.0);
                    self.env.truncate(marks.1);
                    self.inlined.truncate(marks.2);
                    (self.miss, self.bail) = (marks.3, marks.4);
                    self.lazies.truncate(marks.5);
                    self.virt.truncate(marks.6);
                    self.in_step = marks.7;
                }
                let init = if grows {
                    self.embed_as(r, &args[0], ty)?
                } else if rec_start {
                    self.record_on_heap(r, &args[0], ty)?
                } else {
                    self.expr(r, &args[0])?
                };
                let count = if evolve {
                    if self.ty(&args[1])? != Ty::I64 {
                        return None;
                    }
                    Some(self.expr(r, &args[1])?)
                } else {
                    None
                };
                // the state: a value the loop defines, seen by its regions
                let var = Val(self.next);
                self.next += 1;
                self.types.push(ty);
                let done = match done {
                    Some(d) => Some(self.lambda_region(d, var, ty)?),
                    None => None,
                };
                let step = self.step_region(step, var, ty)?;
                Some(self.emit(r, ty, Op::Loop { init, var, count, index: None, done, step, moved: false, extra: Vec::new() }, e.span))
            }
            // match on a number, a truth value, a value kept in registers, a
            // union or a text: each arm's test, then the arm (its names
            // bound) or the next; the last arm must always match (a guard is
            // tested with the arm's names bound, where its pattern matched)
            ExprKind::Match { scrut, arms } if !arms.is_empty() => {
                let st = self.ty(scrut)?;
                if !(matches!(st, Ty::I64 | Ty::F64 | Ty::Bool | Ty::Int(_) | Ty::F32 | Ty::Agg(_)) || self.own_union_ty(st) || is_text(st)) {
                    return None;
                }
                let v = self.expr(r, scrut)?;
                self.arms(r, v, st, arms, ty, e)
            }
            // a value kept in registers, from its parts
            ExprKind::Tuple(xs) | ExprKind::Array(xs) if matches!(ty, Ty::Agg(_)) => {
                let Ty::Agg(t) = ty else { unreachable!() };
                let ps = crate::parts(self.p, t)?;
                if ps.len() != xs.len() {
                    return None;
                }
                let mut vals = Vec::new();
                for (x, pt) in xs.iter().zip(&ps) {
                    // each part already of its place's type (no conversion yet)
                    if self.ty(x)? != Ty::of(self.p, *pt)? {
                        return None;
                    }
                    vals.push(self.expr(r, x)?);
                }
                Some(self.emit(r, ty, Op::Make(vals), e.span))
            }
            // a list of numbers written out with some computed (`[k, k + 1]`
            // where its length is not kept in its type: a `let mut` grown
            // later, more than 16 of them): made whole at once (Op::Join),
            // each number computed here, where the old path boxed each one
            // for the runtime. One of numbers written alone stays with the
            // old path, made once for the whole program.
            // (of f64 too: `[x, y * 2.0]`)
            ExprKind::Array(xs)
                if let Some(nt) = match ty {
                    Ty::List(mimic_check::types::Ty::Arr(mimic_check::types::El::I64, 0)) => Some(Ty::I64),
                    Ty::List(mimic_check::types::Ty::Arr(mimic_check::types::El::F64, 0)) => Some(Ty::F64),
                    // (of numbers proven bytes, typed `[u8]` by the code
                    // generator: each stored as a byte, `[c]` too)
                    Ty::List(mimic_check::types::Ty::Arr(mimic_check::types::El::U8, 0)) => Some(Ty::I64),
                    _ => None,
                } && !xs.is_empty()
                    && (!xs.iter().all(|x| matches!(x.kind, ExprKind::Int(_) | ExprKind::Float(_))) || matches!(ty, Ty::List(mimic_check::types::Ty::Arr(mimic_check::types::El::U8, 0)))) =>
            {
                if xs.iter().any(|x| self.ty(x) != Some(nt)) {
                    return None;
                }
                // (numbers typed bytes by the code generator's proof, a
                // byte slot's: kept to their low byte, which is all they
                // have, so the join's check of each folds away)
                let bytes = matches!(ty, Ty::List(mimic_check::types::Ty::Arr(mimic_check::types::El::U8, 0)));
                let mut ps = Vec::new();
                for x in xs {
                    let v = self.expr(r, x)?;
                    let v = if bytes {
                        let m = self.emit(r, Ty::I64, Op::Int(255), e.span);
                        self.emit(r, Ty::I64, Op::Bin(BinOp::BitAnd, v, m), e.span)
                    } else {
                        v
                    };
                    ps.push(crate::Piece::Num(v));
                }
                Some(self.emit(r, ty, Op::Join(ps), e.span))
            }
            ExprKind::Record { fields, .. } if matches!(ty, Ty::Agg(_)) => {
                let Ty::Agg(t @ mimic_check::types::Ty::Obj(id)) = ty else { return None };
                let tid = mimic_check::types::obj_tid(id);
                let ps = crate::parts(self.p, t)?;
                if fields.len() != ps.len() {
                    return None;
                }
                // written in any order, kept in declaration order (each
                // evaluated where it is written)
                let mut slots: Vec<Option<Val>> = vec![None; ps.len()];
                for (name, x, _) in fields {
                    let k = self.p.types[tid].field_index(name)?;
                    if slots[k].is_some() || self.ty(x)? != Ty::of(self.p, ps[k])? {
                        return None;
                    }
                    slots[k] = Some(self.expr(r, x)?);
                }
                let vals = slots.into_iter().collect::<Option<Vec<_>>>()?;
                Some(self.emit(r, ty, Op::Make(vals), e.span))
            }
            ExprKind::Field { base, name } => {
                let Ty::Agg(bt) = self.ty(base)? else { return None };
                let k = match bt {
                    mimic_check::types::Ty::Tup(_) => name.parse().ok()?,
                    mimic_check::types::Ty::Obj(id) => self.p.types[mimic_check::types::obj_tid(id)].field_index(name)?,
                    _ => return None,
                };
                let ps = crate::parts(self.p, bt)?;
                if Ty::of(self.p, *ps.get(k)?)? != ty {
                    return None;
                }
                let b = self.expr(r, base)?;
                Some(self.emit(r, ty, Op::Get(b, k as u32), e.span))
            }
            // `m[k]` in the branch of `if has(m, k)`: the entry it found
            ExprKind::Index { base, index } if let Some((map, entry, of)) = self.found_entry(base, index) => Some(self.emit(r, ty, Op::MapAt { map, entry, of }, e.span)),
            // an element of a short list at a constant index
            ExprKind::Index { base, index } => {
                let Ty::Agg(bt) = self.ty(base)? else { return None };
                let (_, n) = crate::short_list(bt)?;
                let ExprKind::Int(k) = index.kind else { return None };
                if k < 0 || k >= n as i64 {
                    return None;
                }
                let b = self.expr(r, base)?;
                Some(self.emit(r, ty, Op::Get(b, k as u32), e.span))
            }
            // (the base a variable: reading it has no effects, so the new
            // values can be computed first, in the order written)
            ExprKind::With { base, fields } if matches!(ty, Ty::Agg(_)) && matches!(base.kind, ExprKind::Path(_)) && self.ty(base)? == ty => {
                let Ty::Agg(t @ mimic_check::types::Ty::Obj(id)) = ty else { return None };
                let tid = mimic_check::types::obj_tid(id);
                let ps = crate::parts(self.p, t)?;
                // the new values first (they may read the base), then the base
                let mut news = Vec::new();
                for (name, x, _) in fields {
                    let k = self.p.types[tid].field_index(name)?;
                    if self.ty(x)? != Ty::of(self.p, ps[k])? {
                        return None;
                    }
                    news.push((k, self.expr(r, x)?));
                }
                let mut cur = self.expr(r, base)?;
                for (k, x) in news {
                    cur = self.emit(r, ty, Op::Set(cur, k as u32, x), e.span);
                }
                Some(cur)
            }
            _ => None,
        }
    }
}

/// A list of i64 or f64 on the heap: what a computation element by element
/// makes (`⍳ n`, `xs × 2`).
/// Whether an operation (its regions included) is work the passes after
/// lowering can act on across a call: a list made, changed, reduced or
/// looped over (fused, reused, placed on the stack, appended through). Not
/// reading elements or lengths, arithmetic, a record's fields, or an
/// expression left to the old path: LLVM inlines such a helper as well on
/// its own, and taking its caller onto the IR for it only changes the code
/// (`xxhash32`'s `word`, four indexings: +8% on Linux).
fn ir_work(op: &Op) -> bool {
    match op {
        Op::Map(_) | Op::Reduce(..) | Op::Push { .. } | Op::Put { .. } | Op::Concat { .. } | Op::Join(_) | Op::With { .. } | Op::Loop { .. } => true,
        op => op.regions().iter().any(|g| g.insts.iter().any(|i| ir_work(&i.op))),
    }
}

/// A piece a flatten loop appends: a list of i64, or a short one in
/// registers.
fn i64_piece(t: Ty) -> bool {
    use mimic_check::types::{El, Ty as T};
    t == Ty::List(T::Arr(El::I64, 0)) || matches!(t, Ty::Agg(a) if crate::short_list(a).is_some_and(|(el, _)| el == El::I64))
}

/// A piece a flatten loop appends onto `list`: onto a list of i64, an
/// [`i64_piece`]; onto one of bytes, a list of bytes.
fn list_piece(list: Ty, t: Ty) -> bool {
    use mimic_check::types::{El, Ty as T};
    match list {
        Ty::List(T::Arr(El::U8, 0)) => t == list,
        _ => i64_piece(t),
    }
}

fn elementwise_list(t: Ty) -> bool {
    matches!(t, Ty::List(mimic_check::types::Ty::Arr(mimic_check::types::El::I64 | mimic_check::types::El::F64, 0)))
        || (sized_maps() && matches!(t, Ty::List(mimic_check::types::Ty::Arr(mimic_check::types::El::F32 | mimic_check::types::El::I32 | mimic_check::types::El::Int(_) | mimic_check::types::El::U8, 0))))
}

/// Whether maps over lists of a sized type (`[u16]`, `[f32]`, …) are the
/// IR's own (`MIMIC_IR_SIZED_MAPS=0`: the old path's loops embedded, to
/// compare).
fn sized_maps() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("MIMIC_IR_SIZED_MAPS").as_deref() != Ok("0"))
}

// ---- loops and the variables they change ------------------------------------

/// A piece of a loop's body still to lower (see [`Lower::body_seq`]):
/// statements then a tail, or one expression run as a statement (an `if`
/// that may `break`).
#[derive(Clone, Copy)]
enum Item<'e> {
    Stmts(&'e [Stmt], Option<&'e Expr>, mimic_syntax::Span),
    Expr(&'e Expr),
}

/// Whether an IR type is text.
fn is_text(t: Ty) -> bool {
    matches!(t, Ty::List(mimic_check::types::Ty::Arr(mimic_check::types::El::Char, 0)))
}

/// A loop's state: the variables it carries, their types, and whether a
/// truth value set by `break` follows them.
struct LoopState {
    names: Vec<String>,
    tys: Vec<Ty>,
    broke: bool,
    ty: Ty,
    /// a loop its body can `return` from: the function's result type
    /// (after the truth value of `break`, a truth value set by `return`,
    /// then the value returned unless the function returns nothing)
    ret: Option<Ty>,
}

/// The block an expression holds directly (a block, an `if`'s first
/// branch, an arms body).
fn block_of(x: &Expr) -> Option<&Block> {
    match &x.kind {
        ExprKind::Block(b) | ExprKind::Unsafe(b) | ExprKind::If { then: b, .. } | ExprKind::Arms { body: b, .. } => Some(b),
        _ => None,
    }
}

/// Whether a block inside `e` (`e`'s own included, loops' bodies too, not
/// one inside a lambda) has a statement `pred` holds for.
/// Whether a function's body holds a `return` anywhere (a lambda's
/// included, to be safe). Such a body is never lowered in place: an
/// expression holding it may be left to the old path (embedded), which
/// compiles `return` as leaving the function it is compiled in, which
/// would then be the caller.
fn returns(b: &Block) -> bool {
    let is_ret = |s: &Stmt| matches!(s, Stmt::Return(..));
    fn top(b: &Block, is_ret: &dyn Fn(&Stmt) -> bool) -> bool {
        b.stmts.iter().any(|s| {
            is_ret(s)
                || match s {
                    Stmt::While { body, .. } => top(body, is_ret),
                    Stmt::LetElse { els, .. } => top(els, is_ret),
                    _ => false,
                }
        })
    }
    if top(b, &is_ret) {
        return true;
    }
    let mut found = false;
    b.walk(&mut |x| {
        if let Some(inner) = block_of(x)
            && top(inner, &is_ret)
        {
            found = true;
        }
        if let ExprKind::Lambda { body, .. } = &x.kind
            && has_stmt(body, &is_ret)
        {
            found = true;
        }
    });
    found
}

fn has_stmt(e: &Expr, pred: &dyn Fn(&Stmt) -> bool) -> bool {
    fn scan(b: &Block, pred: &dyn Fn(&Stmt) -> bool) -> bool {
        b.stmts.iter().any(|s| {
            pred(s)
                || match s {
                    Stmt::While { body, .. } => scan(body, pred),
                    Stmt::LetElse { els, .. } => scan(els, pred),
                    _ => false,
                }
        })
    }
    let mut in_lambda: Vec<*const Block> = Vec::new();
    e.walk(&mut |x| {
        if let ExprKind::Lambda { body, .. } = &x.kind {
            body.walk(&mut |y| {
                if let Some(b) = block_of(y) {
                    in_lambda.push(b as *const Block);
                }
            });
        }
    });
    let mut found = false;
    e.walk(&mut |x| {
        if let Some(b) = block_of(x)
            && !in_lambda.contains(&(b as *const Block))
            && scan(b, pred)
        {
            found = true;
        }
    });
    found
}

/// Whether `e`, a block or an `if` run as a statement, assigns a variable
/// or holds a loop: lowered by [`Lower::effect`].
fn changes_vars(e: &Expr) -> bool {
    matches!(e.kind, ExprKind::Block(_) | ExprKind::If { .. } | ExprKind::Match { .. }) && has_stmt(e, &|s| matches!(s, Stmt::Assign { .. } | Stmt::While { .. }))
}

/// The variables assigned anywhere in `b` (its loops and branches too).
fn assigned(b: &Block, out: &mut Vec<String>) {
    fn scan(b: &Block, out: &mut Vec<String>) {
        for s in &b.stmts {
            match s {
                Stmt::Assign { name, .. } if !out.contains(name) => out.push(name.clone()),
                Stmt::While { body, .. } => scan(body, out),
                Stmt::LetElse { els, .. } => scan(els, out),
                _ => {}
            }
        }
    }
    scan(b, out);
    b.walk(&mut |x| {
        if let Some(bb) = block_of(x) {
            scan(bb, out);
        }
    });
}

/// The names `b` assigns a whole value (`x = …`, not `xs[i] = …`), as
/// [`assigned`] finds them.
fn assigned_whole(b: &Block, out: &mut Vec<String>) {
    fn scan(b: &Block, out: &mut Vec<String>) {
        for s in &b.stmts {
            match s {
                Stmt::Assign { name, index: None, .. } if !out.contains(name) => out.push(name.clone()),
                Stmt::While { body, .. } => scan(body, out),
                Stmt::LetElse { els, .. } => scan(els, out),
                _ => {}
            }
        }
    }
    scan(b, out);
    b.walk(&mut |x| {
        if let Some(bb) = block_of(x) {
            scan(bb, out);
        }
    });
}

/// Whether the statements of a loop's body `break` from it (in the body,
/// or in the branches of its `if`s and blocks run as statements; a nested
/// loop's are its own).
fn breaks_here(b: &Block) -> bool {
    b.stmts.iter().any(stmt_breaks) || b.tail.as_deref().is_some_and(tail_breaks)
}

fn stmt_breaks(s: &Stmt) -> bool {
    match s {
        Stmt::Break(_) | Stmt::Return(..) => true,
        Stmt::Expr(e) => tail_breaks(e),
        // (a loop inside that can `return`: so can this one)
        Stmt::While { body, .. } => block_returns(body),
        _ => false,
    }
}

/// Whether the names `b`'s statements bind are only hidden ones (a
/// `for`'s counter, bound, list): none that what follows `b` could read.
fn hidden_lets(b: &Block) -> bool {
    b.stmts.iter().all(|s| match s {
        Stmt::Let { name, .. } => name.starts_with("__"),
        Stmt::LetTuple { .. } | Stmt::LetElse { .. } => false,
        _ => true,
    })
}

/// Whether a `return` is among the statements of `b` or of the blocks
/// inside it (loops' bodies too, not a lambda's).
fn block_returns(b: &Block) -> bool {
    has_stmt(&Expr { kind: ExprKind::Block(b.clone()), span: b.span }, &|s| matches!(s, Stmt::Return(..)))
}

fn tail_breaks(e: &Expr) -> bool {
    match &e.kind {
        ExprKind::If { then, els, .. } => breaks_here(then) || els.as_deref().is_some_and(tail_breaks),
        ExprKind::Block(b) => breaks_here(b),
        ExprKind::Match { arms, .. } => arms.iter().any(|a| tail_breaks(&a.body)),
        _ => false,
    }
}

/// A `for` over a range or a list, as the parser writes it (see its
/// `for_loop`): `while __i < __hi { let x = …; __i = __i + 1; … }`, the
/// counter's and the bound's names.
fn for_counter<'e>(cond: &'e Expr, body: &Block) -> Option<(&'e str, &'e Expr)> {
    let ExprKind::Binary { op: BinOp::Lt, lhs, rhs } = &cond.kind else { return None };
    let (ExprKind::Path(i), ExprKind::Path(hi)) = (&lhs.kind, &rhs.kind) else { return None };
    if i.len() != 1 || hi.len() != 1 || !i[0].starts_with("__i") || !hi[0].starts_with("__hi") {
        return None;
    }
    let Some(Stmt::Assign { name, index: None, value, .. }) = body.stmts.get(1) else { return None };
    let ExprKind::Binary { op: BinOp::Add, lhs: a, rhs: one } = &value.kind else { return None };
    if *name != i[0] || !matches!(&a.kind, ExprKind::Path(p) if *p == *i) || !matches!(one.kind, ExprKind::Int(1)) {
        return None;
    }
    Some((&i[0], rhs))
}

/// A `while` over an index as a person writes it: `while i < n { …; i +=
/// 1 }` (`i = i + 1`), `n` a number, a variable or the length of one that
/// the loop does not change (`assigned`: what it changes), and `i` changed
/// only by that last statement. The counter's name, the bound and the
/// body's statements before that one (the syntax tree's own: the types
/// are known by where its expressions are).
fn while_counter<'e, 'b>(cond: &'e Expr, body: &'b Block, assigned_names: &[String]) -> Option<(&'e str, &'e Expr, &'b [Stmt])> {
    let ExprKind::Binary { op: BinOp::Lt, lhs, rhs } = &cond.kind else { return None };
    let ExprKind::Path(i) = &lhs.kind else { return None };
    if i.len() != 1 {
        return None;
    }
    let fixed = |p: &[String]| p.len() == 1 && p[0] != i[0] && !assigned_names.contains(&p[0]);
    // (a list only written by index keeps its length)
    let mut whole = Vec::new();
    assigned_whole(body, &mut whole);
    let ok_hi = match &rhs.kind {
        ExprKind::Int(_) => true,
        ExprKind::Path(p) => fixed(p),
        ExprKind::Prim { prim: Prim::Len, args } if args.len() == 1 => matches!(&args[0].kind, ExprKind::Path(p) if p.len() == 1 && p[0] != i[0] && !whole.contains(&p[0])),
        _ => false,
    };
    if !ok_hi {
        return None;
    }
    // (the last statement, or the block's tail: `i += 1` as the parser
    // writes it, `{ let __v = i + 1; i = __v }`)
    let tail_stmt = body.tail.as_deref().map(|t| Stmt::Expr(t.clone()));
    let (last, before) = match &tail_stmt {
        Some(t) => (t, body.stmts.as_slice()),
        None => body.stmts.split_last()?,
    };
    let value = match last {
        Stmt::Assign { name, index: None, value, .. } if *name == i[0] => value,
        Stmt::Expr(Expr { kind: ExprKind::Block(b), .. }) => match (b.stmts.as_slice(), &b.tail) {
            ([Stmt::Let { name: v, mutable: false, ty: None, value, .. }, Stmt::Assign { name, index: None, value: back, .. }], None) if *name == i[0] && matches!(&back.kind, ExprKind::Path(p) if p.len() == 1 && p[0] == *v) => value,
            _ => return None,
        },
        _ => return None,
    };
    let ExprKind::Binary { op: BinOp::Add, lhs: a, rhs: one } = &value.kind else { return None };
    if !matches!(&a.kind, ExprKind::Path(p) if *p == *i) || !matches!(one.kind, ExprKind::Int(1)) {
        return None;
    }
    let rest = Block { stmts: before.to_vec(), tail: None, span: body.span };
    let mut inner = Vec::new();
    assigned(&rest, &mut inner);
    if inner.contains(&i[0]) {
        return None;
    }
    // (nor bound anew inside: the last statement would change that one)
    let mut bound = Vec::new();
    rest.bound_names(&mut bound);
    if bound.contains(&i[0]) {
        return None;
    }
    Some((&i[0], rhs, before))
}

impl Lower<'_> {
    /// Records why the function stays on the old path (the first reason).
    /// `name[k] = value` (a map, the value a number or a truth value)
    /// whose value reads `name[k]` only as `name[k]` or as `if has(name, k)
    /// { name[k] } else { d }` (one literal `d` for all), inside arithmetic
    /// on numbers, variables and literals: an [`Op::MapCell`], one lookup.
    /// None, nothing emitted: not that shape. (The runtime adds a missing
    /// key with `d` before the value is computed: right only while nothing
    /// in the value can see the map or stop the program first, which these
    /// limits keep; widen them only with that in mind.) (The runtime adds a missing
    /// key with `d` before the value is computed: right only while nothing
    /// in the value can see the map or stop the program first, which these
    /// limits keep; widen them only with that in mind.)
    #[allow(clippy::too_many_arguments)]
    fn map_cell(&mut self, r: &mut Region, name: &str, cur: Val, t: Ty, k: &Expr, value: &Expr, span: mimic_syntax::Span) -> Option<Val> {
        match &k.kind {
            ExprKind::Path(p) if p.len() == 1 && p[0] != name => {}
            ExprKind::Int(_) | ExprKind::Str(_) => {}
            _ => return None,
        }
        let same_k = |x: &Expr| match (&x.kind, &k.kind) {
            (ExprKind::Path(a), ExprKind::Path(b)) => a == b,
            (ExprKind::Int(a), ExprKind::Int(b)) => a == b,
            (ExprKind::Str(a), ExprKind::Str(b)) => a == b,
            _ => false,
        };
        let is_m = |x: &Expr| matches!(&x.kind, ExprKind::Path(p) if p.len() == 1 && p[0] == name);
        let lit = |x: &Expr| matches!(x.kind, ExprKind::Int(_) | ExprKind::Float(_) | ExprKind::Bool(_));
        let mut cells = Vec::new();
        let mut default: Option<Option<&Expr>> = None;
        let mut names: Vec<String> = Vec::new();
        if let ExprKind::Path(p) = &k.kind {
            names.push(p[0].clone());
        }
        let mut stack = vec![value];
        while let Some(x) = stack.pop() {
            match &x.kind {
                ExprKind::Index { base, index } if is_m(base) && same_k(index) => {
                    if default.replace(None).is_some_and(|d| d.is_some()) {
                        return None;
                    }
                    cells.push(id(x));
                }
                ExprKind::If { cond, then, els: Some(els) } => {
                    let (m, kk, d) = has_then_index_parts(cond, then, els)?;
                    if !is_m(m) || !same_k(kk) || !lit(d) {
                        return None;
                    }
                    // (one default: the same literal each time)
                    if let Some(prev) = default.replace(Some(d)) {
                        let same = match (prev.map(|p| &p.kind), &d.kind) {
                            (Some(ExprKind::Int(a)), ExprKind::Int(b)) => a == b,
                            (Some(ExprKind::Float(a)), ExprKind::Float(b)) => a == b,
                            (Some(ExprKind::Bool(a)), ExprKind::Bool(b)) => a == b,
                            _ => false,
                        };
                        if !same {
                            return None;
                        }
                    }
                    cells.push(id(x));
                }
                // (not `and`/`or`: a read their left side skips)
                ExprKind::Binary { op, lhs, rhs } if !matches!(op, BinOp::And | BinOp::Or) => {
                    stack.push(lhs);
                    stack.push(rhs);
                }
                ExprKind::Unary { expr, .. } => stack.push(expr),
                ExprKind::Block(b) if b.stmts.is_empty() && b.tail.is_some() => stack.push(b.tail.as_deref()?),
                _ if lit(x) => {}
                ExprKind::Path(p) if p.len() == 1 && p[0] != name => {
                    if !names.contains(&p[0]) {
                        names.push(p[0].clone());
                    }
                }
                _ => return None,
            }
        }
        if cells.is_empty() {
            return None;
        }
        let mut uses = Vec::new();
        for n in names {
            let (_, v, vt) = self.env.iter().rev().find(|(x, ..)| *x == n)?.clone();
            if v.0 >= LAZY || !matches!(vt, Ty::I64 | Ty::F64 | Ty::Bool | Ty::Int(_) | Ty::F32 | Ty::List(mimic_check::types::Ty::Arr(mimic_check::types::El::Char, _))) {
                return None;
            }
            uses.push((n, v, vt));
        }
        let key = self.expr(r, k)?;
        let default = match default.flatten() {
            Some(d) => Some(self.expr(r, d)?),
            None => None,
        };
        Some(self.emit(r, t, Op::MapCell { map: cur, name: name.to_string(), key, default, expr: value as *const Expr, uses, cells, moved: false }, span))
    }

    /// `has(m, k)` deciding `then`, which reads `m[k]`: `m` a variable
    /// holding a map whose keys are numbers or texts and whose values are
    /// numbers or truth values, `k` a variable or a whole number written
    /// out, of its key type. The truth value (the entry an
    /// [`Op::MapFind`] gives, ≥ 0) and what `then`'s reads of `m[k]` take
    /// from it. None, nothing emitted: not that shape.
    #[allow(clippy::type_complexity)]
    fn map_find(&mut self, r: &mut Region, cond: &Expr, then: &Block, span: mimic_syntax::Span) -> Option<(Val, (Val, Result<Val, i64>, Val, mimic_check::types::Ty))> {
        let ExprKind::Call { callee, args } = &cond.kind else { return None };
        let ExprKind::Path(path) = &callee.kind else { return None };
        let [m, k] = args.as_slice() else { return None };
        if path.len() == 1 && self.env.iter().any(|(n, ..)| *n == path[0]) {
            return None;
        }
        let Some(Resolved::Fn(f)) = self.p.lookup(self.module, path) else { return None };
        let FnKind::Extern { decl, .. } = &self.p.fns[f].kind else { return None };
        if !decl.intrinsic || decl.name != "has" || self.p.mods[self.p.fns[f].module].name != "prelude" {
            return None;
        }
        let ExprKind::Path(mp) = &m.kind else { return None };
        if mp.len() != 1 {
            return None;
        }
        let Ty::Rec(of) = self.ty(m)? else { return None };
        let vt = crate::map_val_ty(of)?;
        if !crate::map_put_ok(of, self.ty(k)?, vt) {
            return None;
        }
        let (_, mv, _) = self.env.iter().rev().find(|(n, ..)| *n == mp[0])?.clone();
        let key = match &k.kind {
            ExprKind::Path(p) if p.len() == 1 && p[0] != mp[0] => Ok(self.env.iter().rev().find(|(n, ..)| *n == p[0])?.1),
            ExprKind::Int(n) => Err(*n),
            _ => return None,
        };
        if mv.0 >= LAZY || key.is_ok_and(|v| v.0 >= LAZY) {
            return None;
        }
        // (the branch reads `m[k]`: else `has` is all there is)
        let same_k = |x: &Expr| match (&x.kind, &k.kind) {
            (ExprKind::Path(a), ExprKind::Path(b)) => a == b,
            (ExprKind::Int(a), ExprKind::Int(b)) => a == b,
            _ => false,
        };
        let mut reads = false;
        let mut visit = |x: &Expr| {
            if let ExprKind::Index { base, index } = &x.kind
                && matches!(&base.kind, ExprKind::Path(p) if p == mp)
                && same_k(index)
            {
                reads = true;
            }
        };
        then.walk(&mut visit);
        if !reads {
            return None;
        }
        let kv = match key {
            Ok(v) => v,
            Err(n) => self.emit(r, Ty::I64, Op::Int(n), span),
        };
        let entry = self.emit(r, Ty::I64, Op::MapFind { map: mv, key: kv, of }, span);
        let zero = self.emit(r, Ty::I64, Op::Int(0), span);
        let c = self.emit(r, Ty::Bool, Op::Bin(BinOp::Ge, entry, zero), span);
        Some((c, (mv, key, entry, of)))
    }

    /// `m[k]` where an `if has(m, k)` whose branch this is found k, `m`
    /// and `k` the values it looked at: the map, the entry and the map's
    /// type.
    fn found_entry(&self, base: &Expr, index: &Expr) -> Option<(Val, Val, mimic_check::types::Ty)> {
        if self.found.is_empty() {
            return None;
        }
        let ExprKind::Path(mp) = &base.kind else { return None };
        if mp.len() != 1 {
            return None;
        }
        let mv = self.env.iter().rev().find(|(n, ..)| *n == mp[0])?.1;
        let key = match &index.kind {
            ExprKind::Path(p) if p.len() == 1 => Ok(self.env.iter().rev().find(|(n, ..)| *n == p[0])?.1),
            ExprKind::Int(n) => Err(*n),
            _ => return None,
        };
        self.found.iter().rev().find(|(m, k, ..)| *m == mv && *k == key).map(|(m, _, e, of)| (*m, *e, *of))
    }

    fn why_not(&mut self, m: String) -> Option<()> {
        if self.miss.is_none() && self.inline_depth == 0 {
            self.miss = Some(m);
        }
        None
    }

    /// The variables of `env` among `names` a statement at `span` changes,
    /// each bound before it, at `floor` or later (`inside`: names bound
    /// inside the statement too, which must not be such a variable).
    fn carried(&mut self, names: Vec<String>, inside: &[String], floor: usize, span: mimic_syntax::Span) -> Option<Vec<String>> {
        let mut out = Vec::new();
        for n in names {
            let Some(at) = self.env.iter().rposition(|(m, ..)| *m == n) else { continue };
            if inside.contains(&n) {
                return self.why_not(format!("line {}:{}: `{n}` is bound inside a loop or branch that changes the `{n}` outside it", span.line, span.col)).map(|_| Vec::new());
            }
            if at < floor || self.env[at].1.0 >= LAZY {
                return self.why_not(format!("line {}:{}: `{n}` is changed where the change cannot be carried out (an expression's block)", span.line, span.col)).map(|_| Vec::new());
            }
            out.push(n);
        }
        Some(out)
    }

    /// The type of a state made of values of types `tys`: the one value's,
    /// else a tuple in registers (numbers, truth values and short lists),
    /// else, with values on the heap, its parts ([`Ty::Parts`], at most 8).
    fn state_ty(&mut self, tys: &[Ty], span: mimic_syntax::Span) -> Option<Ty> {
        match tys {
            [] => Some(Ty::Unit),
            [t] => Some(*t),
            _ => {
                let mut cs = Vec::new();
                let mut heap = false;
                // (a tuple or record in registers among them: only with no
                // value on the heap, all of it in registers)
                let mut regs = None;
                for t in tys {
                    cs.push(match t {
                        Ty::I64 => mimic_check::types::Ty::I64,
                        Ty::F64 => mimic_check::types::Ty::F64,
                        Ty::Bool => mimic_check::types::Ty::Bool,
                        Ty::Agg(c) if crate::short_list(*c).is_some() => *c,
                        Ty::Agg(c) => {
                            regs = Some(*t);
                            *c
                        }
                        Ty::List(c) | Ty::Rec(c) => {
                            heap = true;
                            *c
                        }
                        _ => {
                            return self.why_not(format!("line {}:{}: a loop or branch changes a value of type `{}` along with others (not covered yet)", span.line, span.col, t.name())).map(|_| Ty::Unit);
                        }
                    });
                }
                let t = mimic_check::types::Ty::Tup(mimic_check::types::tuple_id(&cs));
                if let Some(a) = regs.filter(|_| heap || crate::parts(self.p, t).is_none()) {
                    return self.why_not(format!("line {}:{}: a loop or branch changes a value of type `{}` along with others (not covered yet)", span.line, span.col, a.name())).map(|_| Ty::Unit);
                }
                if heap {
                    if cs.len() > 8 {
                        return self.why_not(format!("line {}:{}: a loop or branch changes more than 8 variables, values on the heap among them", span.line, span.col)).map(|_| Ty::Unit);
                    }
                    return Some(Ty::Parts(t));
                }
                if crate::parts(self.p, t).is_none() {
                    return self.why_not(format!("line {}:{}: a loop or branch changes more numbers than registers hold", span.line, span.col)).map(|_| Ty::Unit);
                }
                Some(Ty::Agg(t))
            }
        }
    }

    /// The current values of `names`.
    fn values_of(&self, names: &[String]) -> Option<Vec<Val>> {
        names.iter().map(|n| self.env.iter().rev().find(|(m, ..)| m == n).map(|e| e.1)).collect()
    }

    /// `vals` as one value of type `ty` (see [`Self::state_ty`]).
    fn pack(&mut self, r: &mut Region, vals: Vec<Val>, ty: Ty, span: mimic_syntax::Span) -> Val {
        match vals.len() {
            0 => self.emit(r, Ty::Unit, Op::Unit, span),
            1 => vals[0],
            _ if matches!(ty, Ty::Parts(_)) => {
                let moves = vec![false; vals.len()];
                self.emit(r, ty, Op::Pack { parts: vals, moves }, span)
            }
            _ => self.emit(r, ty, Op::Make(vals), span),
        }
    }

    /// `names` (of types `tys`) bound to the parts of `v`, a value packed
    /// by [`Self::pack`] (as many parts as `n`). Of [`Ty::Parts`], each
    /// part is taken (owned), every one of them (none left behind), unless
    /// `borrow` (a loop's `done`, which only reads its state).
    #[allow(clippy::too_many_arguments)]
    fn unpack(&mut self, r: &mut Region, v: Val, names: &[String], tys: &[Ty], n: usize, borrow: bool, span: mimic_syntax::Span) {
        if n == 1 {
            if let Some(name) = names.first() {
                self.env.push((name.clone(), v, tys[0]));
            }
            return;
        }
        let parts = matches!(self.types[v.0 as usize], Ty::Parts(_)) && !borrow;
        for (k, (name, t)) in names.iter().zip(tys).enumerate() {
            let op = if parts { Op::Part(v, k as u32) } else { Op::Get(v, k as u32) };
            let x = self.emit(r, *t, op, span);
            self.env.push((name.clone(), x, *t));
        }
    }

    /// `e`, a block or an `if` run as a statement whose blocks assign
    /// variables bound before it (at `floor` or later) or hold loops: each
    /// such variable bound after it to the value it holds there.
    fn effect(&mut self, r: &mut Region, e: &Expr, floor: usize) -> Option<()> {
        let mut names = Vec::new();
        let mut inside = Vec::new();
        match &e.kind {
            ExprKind::Block(b) => {
                assigned(b, &mut names);
                b.bound_names(&mut inside);
            }
            ExprKind::If { .. } | ExprKind::Match { .. } => {
                // (every block of the `if`, the `else` branches included;
                // every arm of a `match`)
                e.walk(&mut |x| {
                    if let Some(bb) = block_of(x) {
                        assigned(bb, &mut names);
                    }
                });
                e.walk(&mut |x| {
                    if let Some(bb) = block_of(x) {
                        bb.bound_names(&mut inside);
                    }
                });
            }
            _ => return None,
        }
        // (a name bound inside before it is assigned is the inner one: a
        // `let mut` of the block's own)
        let names = self.carried(names, &inside, floor, e.span)?;
        match &e.kind {
            ExprKind::Block(b) => {
                let mark = self.env.len();
                self.stmts_in(r, &b.stmts, b.tail.as_deref(), b.span, floor, true)?;
                let vals = self.values_of(&names)?;
                let tys: Vec<Ty> = vals.iter().map(|v| self.types[v.0 as usize]).collect();
                self.env.truncate(mark);
                for ((n, v), t) in names.iter().zip(vals).zip(tys) {
                    self.env.push((n.clone(), v, t));
                }
                Some(())
            }
            ExprKind::If { cond, then, els } => {
                if self.ty(cond)? != Ty::Bool {
                    return None;
                }
                let tys: Vec<Ty> = self.values_of(&names)?.iter().map(|v| self.types[v.0 as usize]).collect();
                let ty = self.state_ty(&tys, e.span)?;
                // (`if has(m, k) { … m[k] … }`: as an `if` giving a value)
                let found = self.map_find(r, cond, then, e.span);
                let c = match found {
                    Some((c, _)) => c,
                    None => self.expr(r, cond)?,
                };
                let mut t = Region::default();
                let n_found = self.found.len();
                if let Some((_, f)) = found {
                    self.found.push(f);
                }
                let tv = self.changed_branch(&mut t, Some(BranchOf::Block(then)), &names, &tys, ty, floor, e.span);
                self.found.truncate(n_found);
                let tv = tv?;
                t.result = Some(tv);
                let mut f = Region::default();
                let other = match els.as_deref() {
                    None => None,
                    Some(Expr { kind: ExprKind::Block(b), .. }) => Some(BranchOf::Block(b)),
                    Some(x @ Expr { kind: ExprKind::If { .. }, .. }) => Some(BranchOf::Expr(x)),
                    Some(_) => return None,
                };
                let fv = self.changed_branch(&mut f, other, &names, &tys, ty, floor, e.span)?;
                f.result = Some(fv);
                let v = self.emit(r, ty, Op::If { cond: c, then: t, els: f }, e.span);
                self.unpack(r, v, &names, &tys, names.len(), false, e.span);
                Some(())
            }
            // each arm's test, then the arm or the next (as `arms`)
            ExprKind::Match { scrut, arms } => {
                // (one that changes nothing outside it: a value as any)
                if names.is_empty() {
                    return self.expr(r, e).map(|_| ());
                }
                let vt = self.match_on(scrut, arms, e.span)?;
                let tys: Vec<Ty> = self.values_of(&names)?.iter().map(|v| self.types[v.0 as usize]).collect();
                let ty = self.state_ty(&tys, e.span)?;
                let x = self.expr(r, scrut)?;
                let v = self.changed_arms(r, x, vt, arms, &names, &tys, ty, floor, e.span)?;
                self.unpack(r, v, &names, &tys, names.len(), false, e.span);
                Some(())
            }
            _ => None,
        }
    }

    /// The type of a `match`'s value when the IR tests its arms itself
    /// (as `arms`: a number, a truth value, a value in registers, a union
    /// or a text, guards included).
    fn match_on(&mut self, scrut: &Expr, arms: &[Arm], span: mimic_syntax::Span) -> Option<Ty> {
        let vt = self.ty(scrut)?;
        if arms.is_empty() || !(matches!(vt, Ty::I64 | Ty::F64 | Ty::Bool | Ty::Int(_) | Ty::F32 | Ty::Agg(_)) || self.own_union_ty(vt) || is_text(vt)) {
            return self.why_not(format!("line {}:{}: a `match` changing variables or leaving a loop, on a value of another kind (not covered yet)", span.line, span.col)).map(|_| vt);
        }
        Some(vt)
    }

    /// The arms of a `match` run for what they change (`names`): their
    /// values after it, packed as `ty`.
    #[allow(clippy::too_many_arguments)]
    fn changed_arms(&mut self, g: &mut Region, v: Val, vt: Ty, arms: &[Arm], names: &[String], tys: &[Ty], ty: Ty, floor: usize, span: mimic_syntax::Span) -> Option<Val> {
        let arm = &arms[0];
        let body = match &arm.body.kind {
            ExprKind::Block(b) => BranchOf::Block(b),
            _ => BranchOf::Expr(&arm.body),
        };
        let test = if arms.len() == 1 && self.own_union_ty(vt) && arm.guard.is_none() { None } else { self.arm_test(g, v, vt, arm)? };
        let mark = self.env.len();
        let out = match test {
            None => {
                let x = self.bind(g, v, vt, &arm.pat).and_then(|_| self.changed_branch(g, Some(body), names, tys, ty, floor, span));
                self.env.truncate(mark);
                x?
            }
            Some(c) => {
                if arms.len() == 1 {
                    return None;
                }
                let mut t = Region::default();
                let tv = self.bind(&mut t, v, vt, &arm.pat).and_then(|_| self.changed_branch(&mut t, Some(body), names, tys, ty, floor, span));
                self.env.truncate(mark);
                t.result = Some(tv?);
                let mut f = Region::default();
                let fv = self.changed_arms(&mut f, v, vt, &arms[1..], names, tys, ty, floor, span)?;
                f.result = Some(fv);
                self.emit(g, ty, Op::If { cond: c, then: t, els: f }, span)
            }
        };
        Some(out)
    }

    /// The arms of a `match` in a loop's step that may `break` or
    /// `return`, each followed by the rest of the step (`rest`).
    #[allow(clippy::too_many_arguments)]
    fn step_arms(&mut self, g: &mut Region, v: Val, vt: Ty, arms: &[Arm], rest: &[Item], st: &LoopState, floor: usize, span: mimic_syntax::Span) -> Option<Val> {
        let arm = &arms[0];
        let test = if arms.len() == 1 && self.own_union_ty(vt) && arm.guard.is_none() { None } else { self.arm_test(g, v, vt, arm)? };
        let mark = self.env.len();
        let mut more = vec![Item::Expr(&arm.body)];
        more.extend_from_slice(rest);
        let out = match test {
            None => {
                let x = self.bind(g, v, vt, &arm.pat).and_then(|_| self.body_seq(g, more, st, floor));
                self.env.truncate(mark);
                x?
            }
            Some(c) => {
                if arms.len() == 1 {
                    return None;
                }
                let mut t = Region::default();
                let tv = self.bind(&mut t, v, vt, &arm.pat).and_then(|_| self.body_seq(&mut t, more, st, floor));
                self.env.truncate(mark);
                t.result = Some(tv?);
                let mut f = Region::default();
                let fv = self.step_arms(&mut f, v, vt, &arms[1..], rest, st, floor, span)?;
                f.result = Some(fv);
                self.emit(g, st.ty, Op::If { cond: c, then: t, els: f }, span)
            }
        };
        Some(out)
    }

    /// A branch of an `if` run for what it changes: `names`' values after
    /// it, packed as `ty`.
    #[allow(clippy::too_many_arguments)]
    fn changed_branch(&mut self, g: &mut Region, b: Option<BranchOf>, names: &[String], tys: &[Ty], ty: Ty, floor: usize, span: mimic_syntax::Span) -> Option<Val> {
        let mark = self.env.len();
        match b {
            Some(BranchOf::Block(b)) => {
                self.stmts_in(g, &b.stmts, b.tail.as_deref(), b.span, floor, true)?;
            }
            Some(BranchOf::Expr(x)) if changes_vars(x) => self.effect(g, x, floor)?,
            Some(BranchOf::Expr(x)) => {
                self.expr(g, x)?;
            }
            None => {}
        }
        let vals = self.values_of(names)?;
        self.env.truncate(mark);
        if vals.iter().zip(tys).any(|(v, t)| self.types[v.0 as usize] != *t) {
            return None;
        }
        Some(self.pack(g, vals, ty, span))
    }

    /// `e` as a value of type `want`: itself when of that type; a short list
    /// kept in registers (`[x y]`) made a list on the heap where `want` is
    /// a list of its numbers, as the old path makes it.
    fn value_as(&mut self, r: &mut Region, e: &Expr, want: Ty) -> Option<Val> {
        // (`[]`, its element type left open: the empty list of `want`)
        if matches!(&e.kind, ExprKind::Array(xs) if xs.is_empty()) && matches!(want, Ty::List(_)) && self.ty(e).is_none() {
            return self.embed_as(r, e, want);
        }
        let t = self.ty(e)?;
        if t == want {
            return self.expr(r, e);
        }
        if matches!((t, want), (Ty::Agg(a), Ty::List(mimic_check::types::Ty::Arr(el, 0))) if crate::short_list(a).is_some_and(|(k, _)| k == el && k != mimic_check::types::El::Bool)) {
            return self.embed_as(r, e, want);
        }
        if self.regs_to_rec(t, want) {
            let v = self.expr(r, e)?;
            return self.rec_of_regs(r, v, want, e.span);
        }
        None
    }

    /// Whether a value of type `t` is a record kept in registers (a shape
    /// of its lists' lengths known) of the plain record `want` on the heap:
    /// `P { x: p, tag: [p, p] }` where the function returns, or a variable
    /// holds, a `P` also made as `P { x: 0, tag: ⍬ }`.
    fn regs_to_rec(&self, t: Ty, want: Ty) -> bool {
        crate::rec_shapes()
            && matches!((t, want), (Ty::Agg(mimic_check::types::Ty::Obj(a)), Ty::Rec(mimic_check::types::Ty::Obj(b))) if mimic_check::types::obj_tid(a) == b as usize)
    }

    /// `v`, a record kept in registers, made the plain record `want` on
    /// the heap ([`Self::regs_to_rec`]): its numbers as they are, each
    /// short list made a list of its numbers.
    fn rec_of_regs(&mut self, r: &mut Region, v: Val, want: Ty, span: mimic_syntax::Span) -> Option<Val> {
        let t = self.types[v.0 as usize];
        if !self.regs_to_rec(t, want) {
            return None;
        }
        let (Ty::Agg(a), Ty::Rec(mimic_check::types::Ty::Obj(b))) = (t, want) else { return None };
        let tid = b as usize;
        let td = &self.p.types[tid];
        let mimic_syntax::ast::TypeKind::Record(fs) = &td.decl.kind else { return None };
        let ps = crate::parts(self.p, a)?;
        if ps.len() != fs.len() {
            return None;
        }
        let mut fields = Vec::new();
        for (k, (_, ft, _)) in fs.iter().enumerate() {
            let fw = Ty::of(self.p, mimic_check::types::ann_in(self.p, td.module, ft)?)?;
            let pt = Ty::of(self.p, ps[k])?;
            let g = self.emit(r, pt, Op::Get(v, k as u32), span);
            if pt == fw {
                fields.push(g);
                continue;
            }
            let (Ty::Agg(sl), Ty::List(mimic_check::types::Ty::Arr(el, 0))) = (pt, fw) else { return None };
            let (se, n) = crate::short_list(sl)?;
            if se != el || se == mimic_check::types::El::Bool {
                return None;
            }
            let et = Ty::of_el_ir(el);
            let pieces = (0..n).map(|j| crate::Piece::Num(self.emit(r, et, Op::Get(g, j), span))).collect();
            fields.push(self.emit(r, fw, Op::Join(pieces), span));
        }
        Some(self.emit(r, want, Op::Record { tid, var: None, moves: vec![false; fields.len()], fields }, span))
    }

    /// Whether `e`, a statement of the function's own body, is an `if` or a
    /// block holding a `return` ([`Self::ret_stmt`]) that the IR lowers so.
    fn ret_stmt_ok(&self, e: &Expr) -> bool {
        self.inline_depth == 0 && self.in_step == 0 && matches!(e.kind, ExprKind::If { .. } | ExprKind::Block(_)) && has_stmt(e, &|s| matches!(s, Stmt::Return(..)))
    }

    /// A statement `if` or block `e` of the function's own body holding a
    /// `return`, `rest` and `tail` after it: each branch lowered with what
    /// follows `e` at its end ([`Self::cont`]), so a branch that returns
    /// (from a loop inside it too) gives the function's result as the body
    /// itself does, and one that does not goes on with the rest.
    #[allow(clippy::too_many_arguments)]
    fn ret_stmt(&mut self, r: &mut Region, e: &Expr, rest: &[Stmt], tail: Option<&Expr>, span: mimic_syntax::Span, floor: usize) -> Option<Val> {
        // (what follows is copied into each branch: a few times at most)
        self.rets += 1;
        if self.rets > 8 {
            return self.why_not(format!("line {}:{}: more than 8 statements holding a `return` (each copies what follows it)", e.span.line, e.span.col)).map(|_| Val(0));
        }
        self.cont.push(Cont { stmts: rest as *const [Stmt], tail: tail.map_or(std::ptr::null(), |t| t as *const Expr), span, floor });
        let v = self.ret_branches(r, e, floor);
        self.cont.pop();
        v
    }

    /// [`Self::ret_stmt`]'s `e`, what follows it on [`Self::cont`].
    fn ret_branches(&mut self, r: &mut Region, e: &Expr, floor: usize) -> Option<Val> {
        // (the names bound inside stay in scope for what follows: none
        // may be one bound outside it)
        let mut inner = Vec::new();
        match &e.kind {
            ExprKind::Block(b) => b.bound_names(&mut inner),
            _ => Block { stmts: vec![Stmt::Expr(e.clone())], tail: None, span: e.span }.bound_names(&mut inner),
        }
        if let Some(n) = inner.iter().find(|n| self.env.iter().any(|(m, ..)| m == *n)) {
            return self.why_not(format!("line {}:{}: `{n}` is bound again inside a statement holding a `return`", e.span.line, e.span.col)).map(|_| Val(0));
        }
        let ty = self.ret;
        match &e.kind {
            ExprKind::Block(b) => {
                self.top = true;
                self.stmts_in(r, &b.stmts, b.tail.as_deref(), b.span, floor, false)
            }
            ExprKind::If { cond, then, els } => {
                if self.ty(cond)? != Ty::Bool {
                    return None;
                }
                let c = self.expr(r, cond)?;
                let mark = self.env.len();
                let mut t = Region::default();
                self.top = true;
                let tv = self.stmts_in(&mut t, &then.stmts, then.tail.as_deref(), then.span, floor, false);
                self.env.truncate(mark);
                let mut f = Region::default();
                self.top = true;
                let fv = match els.as_deref() {
                    None => self.stmts_in(&mut f, &[], None, e.span, floor, false),
                    Some(Expr { kind: ExprKind::Block(b), .. }) => self.stmts_in(&mut f, &b.stmts, b.tail.as_deref(), b.span, floor, false),
                    // (`else if`: its branches followed by the rest too)
                    Some(x @ Expr { kind: ExprKind::If { .. }, .. }) => self.ret_branches(&mut f, x, floor),
                    Some(_) => None,
                };
                self.top = false;
                self.env.truncate(mark);
                let (mut tv, mut fv) = (tv?, fv?);
                for (g, v) in [(&mut t, &mut tv), (&mut f, &mut fv)] {
                    if self.regs_to_rec(self.types[v.0 as usize], ty) {
                        *v = self.rec_of_regs(g, *v, ty, e.span)?;
                    }
                    if self.types[v.0 as usize] != ty {
                        if ty != Ty::Unit {
                            return None;
                        }
                        // (a function giving nothing: nothing either way)
                        *v = self.emit(g, Ty::Unit, Op::Unit, e.span);
                    }
                }
                t.result = Some(tv);
                f.result = Some(fv);
                Some(self.emit(r, ty, Op::If { cond: c, then: t, els: f }, e.span))
            }
            _ => None,
        }
    }

    /// The end of a branch of a statement holding a `return` (see
    /// [`Self::cont`]): `tail` run for what it does (its value unused),
    /// then `c`, what follows the statement.
    fn then_rest(&mut self, r: &mut Region, c: Cont, tail: Option<&Expr>, floor: usize) -> Option<Val> {
        if let Some(t) = tail {
            if self.ret_stmt_ok(t) {
                // (it holds a `return` too: its branches, each followed by `c`)
                self.cont.push(c);
                let v = self.ret_branches(r, t, floor);
                self.cont.pop();
                return v;
            }
            if changes_vars(t) {
                self.effect(r, t, floor)?;
            } else {
                self.expr(r, t)?;
            }
        }
        // (SAFETY: `c` points into the function's declaration, which
        // outlives its lowering)
        let (stmts, tail) = unsafe { (&*c.stmts, c.tail.as_ref()) };
        self.top = true;
        self.stmts_in(r, stmts, tail, c.span, c.floor, false)
    }

    /// After a loop in the function's own body that can `return`: what it
    /// returned when it did (`returned`), else the rest of the body.
    #[allow(clippy::too_many_arguments)]
    fn returned_or_rest(&mut self, r: &mut Region, returned: Val, value: Val, rest: &[Stmt], tail: Option<&Expr>, span: mimic_syntax::Span, floor: usize, at: mimic_syntax::Span) -> Option<Val> {
        if self.inline_depth > 0 || self.in_step > 0 {
            return self.why_not(format!("line {}:{}: a `return` inside a loop of a body lowered in place (not covered yet)", at.line, at.col)).map(|_| value);
        }
        let then = Region { result: Some(value), ..Default::default() };
        let mut els = Region::default();
        let ty = self.ret;
        // (a last value of another type the function's can take, `[x]`
        // where it returns a list: the rest, then that value as one)
        let ev = match tail {
            Some(t) if ty != Ty::Unit && self.cont.is_empty() && self.ty(t).is_none_or(|tt| tt != ty) && matches!(t.kind, ExprKind::Array(_)) => {
                let mark = self.env.len();
                let v = self.stmts_in(&mut els, rest, None, span, floor, true).and_then(|_| self.value_as(&mut els, t, ty));
                self.env.truncate(mark);
                v
            }
            _ => {
                self.top = true;
                let ev = self.stmts_in(&mut els, rest, tail, span, floor, false);
                self.top = false;
                ev
            }
        };
        let mut ev = ev?;
        if self.regs_to_rec(self.types[ev.0 as usize], ty) {
            ev = self.rec_of_regs(&mut els, ev, ty, span)?;
        }
        if self.types[ev.0 as usize] != ty {
            if ty != Ty::Unit {
                return None;
            }
            // (a function giving nothing: nothing either way)
            ev = self.emit(&mut els, Ty::Unit, Op::Unit, span);
        }
        els.result = Some(ev);
        Some(self.emit(r, ty, Op::If { cond: returned, then, els }, at))
    }

    /// `while cond { body }` (and a `for`, a `while` over a hidden counter):
    /// the IR loop, its state the variables its body changes (bound at
    /// `floor` or later), each bound after it to its last value. A `for`
    /// with no `break` counts its steps (its counter the step's index); a
    /// loop that can `break` carries a truth value set where it does,
    /// asked before the condition; one that can `return`, another truth
    /// value and the value returned, which are given back (Some(Some)).
    fn while_loop(&mut self, r: &mut Region, cond: &Expr, body: &Block, span: mimic_syntax::Span, floor: usize) -> Option<Option<(Val, Val)>> {
        if self.ty(cond)? != Ty::Bool {
            return None;
        }
        let mut names = Vec::new();
        assigned(body, &mut names);
        let mut inside = Vec::new();
        body.bound_names(&mut inside);
        let names = self.carried(names, &inside, floor, span)?;
        let breaks = breaks_here(body);
        let counter = for_counter(cond, body).filter(|(i, _)| !breaks && names.iter().any(|n| n == i));
        if let Some((i, hi)) = counter {
            let state: Vec<String> = names.iter().filter(|n| *n != i).cloned().collect();
            if !state.is_empty() {
                return self.counted_loop(r, i, hi, &body.stmts, body.tail.as_deref(), state, span).map(|_| None);
            }
        }
        // `while i < n { …; i += 1 }`, `n` not changed in the loop and `i`
        // only by its last statement: the same counted loop, `i` then
        // `max(n, i)` as the `while` leaves it
        if let Some((i, hi, rest)) = while_counter(cond, body, &names).filter(|_| !breaks && !block_returns(body)) {
            let state: Vec<String> = names.iter().filter(|n| *n != i).cloned().collect();
            // (a counter and a bound of i64, else the `while` as it is)
            let ints = self.values_of(&[i.to_string()]).is_some_and(|v| self.types[v[0].0 as usize] == Ty::I64) && self.ty(hi) == Some(Ty::I64);
            if !state.is_empty() && ints {
                let top = self.counted_loop(r, i, hi, rest, None, state, span)?;
                self.env.push((i.to_string(), top, Ty::I64));
                return Some(None);
            }
        }
        // (a `return` inside: the function's result a number, a truth
        // value, nothing, a short list in registers, or a list or record on
        // the heap, which the state holds as null until the `return` sets it)
        let ret = block_returns(body).then_some(self.ret);
        if let Some(t) = ret
            && !(matches!(t, Ty::I64 | Ty::F64 | Ty::Bool | Ty::Int(_) | Ty::F32 | Ty::Cplx(_) | Ty::Unit | Ty::List(_) | Ty::Rec(_)) || matches!(t, Ty::Agg(c) if crate::parts(self.p, c).is_some()))
        {
            return self.why_not(format!("line {}:{}: a `return` of a `{}` inside a loop (not covered yet)", span.line, span.col, t.name())).map(|_| None);
        }
        let vals = self.values_of(&names)?;
        let mut tys: Vec<Ty> = vals.iter().map(|v| self.types[v.0 as usize]).collect();
        let n_names = tys.len();
        if breaks {
            tys.push(Ty::Bool);
        }
        if let Some(t) = ret {
            tys.push(Ty::Bool);
            match self.ret_flat(t) {
                Some(ps) => tys.extend(ps),
                None if t != Ty::Unit => tys.push(t),
                None => {}
            }
        }
        let ty = self.state_ty(&tys, span)?;
        if ty == Ty::Unit {
            return self.why_not(format!("line {}:{}: a loop that changes no variable (not covered yet)", span.line, span.col)).map(|_| None);
        }
        tys.truncate(n_names);
        let st = LoopState { names, tys, broke: breaks, ty, ret };
        let parts = st.names.len() + st.broke as usize + ret.map_or(0, |t| 1 + self.ret_width(t));
        let mut init_vals = vals;
        if breaks {
            init_vals.push(self.emit(r, Ty::Bool, Op::Bool(false), span));
        }
        if let Some(t) = ret {
            init_vals.push(self.emit(r, Ty::Bool, Op::Bool(false), span));
            match self.ret_flat(t) {
                Some(ps) => {
                    for pt in ps {
                        init_vals.push(self.zero(r, pt, span));
                    }
                }
                None if t != Ty::Unit => init_vals.push(self.zero(r, t, span)),
                None => {}
            }
        }
        let init = self.pack(r, init_vals, ty, span);
        let var = Val(self.next);
        self.next += 1;
        self.types.push(ty);
        // until: it broke, or the condition no longer holds
        let mut d = Region::default();
        let mark = self.env.len();
        self.unpack(&mut d, var, &st.names, &st.tys, parts, true, span);
        let stop = if breaks {
            let b = if parts == 1 { var } else { self.emit(&mut d, Ty::Bool, Op::Get(var, st.names.len() as u32), span) };
            let mut yes = Region::default();
            let t = self.emit(&mut yes, Ty::Bool, Op::Bool(true), span);
            yes.result = Some(t);
            let mut no = Region::default();
            let c = self.expr(&mut no, cond);
            let c = c.map(|c| self.emit(&mut no, Ty::Bool, Op::Un(UnOp::Not, c), span));
            no.result = c;
            c.map(|_| self.emit(&mut d, Ty::Bool, Op::If { cond: b, then: yes, els: no }, span))
        } else {
            let c = self.expr(&mut d, cond);
            c.map(|c| self.emit(&mut d, Ty::Bool, Op::Un(UnOp::Not, c), span))
        };
        self.env.truncate(mark);
        d.result = Some(stop?);
        // the step: the body, the state's next value its result
        let mut g = Region::default();
        self.unpack(&mut g, var, &st.names, &st.tys, parts, false, span);
        let next = self.body_seq(&mut g, vec![Item::Stmts(&body.stmts, body.tail.as_deref(), body.span)], &st, mark);
        self.env.truncate(mark);
        g.result = Some(next?);
        let v = self.emit(r, ty, Op::Loop { init, var, count: None, index: None, done: Some(d), step: g, moved: false, extra: Vec::new() }, span);
        // (whether it returned, and what: read before the parts are taken)
        let out = match ret {
            Some(t) => {
                let k = (st.names.len() + st.broke as usize) as u32;
                let returned = self.emit(r, Ty::Bool, Op::Get(v, k), span);
                // (a list or record: taken, owned; null unless it returned)
                let value = match t {
                    Ty::Unit => self.emit(r, Ty::Unit, Op::Unit, span),
                    // (a tuple or record in registers, held as its parts)
                    Ty::Agg(_) if let Some(ps) = self.ret_flat(t) => {
                        let xs = ps.iter().enumerate().map(|(j, pt)| self.emit(r, *pt, Op::Get(v, k + 1 + j as u32), span)).collect();
                        self.emit(r, t, Op::Make(xs), span)
                    }
                    Ty::List(_) | Ty::Rec(_) => self.emit(r, t, Op::Part(v, k + 1), span),
                    _ => self.emit(r, t, Op::Get(v, k + 1), span),
                };
                Some((returned, value))
            }
            None => None,
        };
        self.unpack(r, v, &st.names, &st.tys, parts, false, span);
        Some(out)
    }

    /// A tuple or record in registers a loop returns (not a short list): the
    /// types of its parts, which the loop's state holds one by one.
    fn ret_flat(&self, t: Ty) -> Option<Vec<Ty>> {
        let Ty::Agg(c) = t else { return None };
        if crate::short_list(c).is_some() {
            return None;
        }
        crate::parts(self.p, c)?.into_iter().map(|pt| Ty::of(self.p, pt)).collect()
    }

    /// How many parts of a loop's state hold the value it returns.
    fn ret_width(&self, t: Ty) -> usize {
        match self.ret_flat(t) {
            Some(ps) => ps.len(),
            None => (t != Ty::Unit) as usize,
        }
    }

    /// A number, a truth value, nothing, a short list of zeros, or no list
    /// or record yet (null), as a loop's state starts what it has not set
    /// yet.
    fn zero(&mut self, r: &mut Region, t: Ty, span: mimic_syntax::Span) -> Val {
        match t {
            Ty::F64 => self.emit(r, t, Op::Float(0.0), span),
            Ty::Bool => self.emit(r, t, Op::Bool(false), span),
            Ty::I64 => self.emit(r, t, Op::Int(0), span),
            Ty::List(_) | Ty::Rec(_) => self.emit(r, t, Op::Null, span),
            Ty::Agg(c) if let Some((el, n)) = crate::short_list(c) => {
                let et = match el {
                    mimic_check::types::El::F64 => Ty::F64,
                    mimic_check::types::El::Bool => Ty::Bool,
                    _ => Ty::I64,
                };
                let xs = (0..n).map(|_| self.zero(r, et, span)).collect();
                self.emit(r, t, Op::Make(xs), span)
            }
            // (a tuple or record in registers: each part's)
            Ty::Agg(c) if let Some(ps) = crate::parts(self.p, c) => {
                let mut xs = Vec::new();
                for pt in ps {
                    let Some(it) = Ty::of(self.p, pt) else { return self.emit(r, Ty::Unit, Op::Unit, span) };
                    xs.push(self.zero(r, it, span));
                }
                self.emit(r, t, Op::Make(xs), span)
            }
            _ => self.emit(r, Ty::Unit, Op::Unit, span),
        }
    }

    /// A `for` with no `break` over `lo ‥ hi` (`i`'s value now, and `hi`):
    /// a loop of `hi - lo` steps (none when below), `i` the step's index
    /// plus `lo`, its state the variables `state` the body changes.
    #[allow(clippy::too_many_arguments)]
    fn counted_loop(&mut self, r: &mut Region, i: &str, hi: &Expr, stmts: &[Stmt], tail: Option<&Expr>, state: Vec<String>, span: mimic_syntax::Span) -> Option<Val> {
        let lo = self.values_of(&[i.to_string()])?[0];
        if self.types[lo.0 as usize] != Ty::I64 || self.ty(hi)? != Ty::I64 {
            return None;
        }
        let vals = self.values_of(&state)?;
        let tys: Vec<Ty> = vals.iter().map(|v| self.types[v.0 as usize]).collect();
        let ty = self.state_ty(&tys, span)?;
        let h = self.expr(r, hi)?;
        // max(hi, lo) - lo: 0 for an empty range, where `hi - lo` could
        // wrap (a range from near the largest number to near the smallest)
        let top = self.emit(r, Ty::I64, Op::Bin(BinOp::Max, h, lo), span);
        let count = self.emit(r, Ty::I64, Op::Bin(BinOp::Sub, top, lo), span);
        let init = self.pack(r, vals, ty, span);
        let var = Val(self.next);
        self.next += 1;
        self.types.push(ty);
        let index = Val(self.next);
        self.next += 1;
        self.types.push(Ty::I64);
        let mut g = Region::default();
        let mark = self.env.len();
        self.unpack(&mut g, var, &state, &tys, state.len(), false, span);
        let iv = self.emit(&mut g, Ty::I64, Op::Bin(BinOp::Add, lo, index), span);
        self.env.push((i.to_string(), iv, Ty::I64));
        let out = self.stmts_in(&mut g, stmts, tail, span, mark, true).and_then(|_| self.values_of(&state));
        self.env.truncate(mark);
        let out = out?;
        if out.iter().zip(&tys).any(|(v, t)| self.types[v.0 as usize] != *t) {
            return None;
        }
        g.result = Some(self.pack(&mut g, out, ty, span));
        let v = self.emit(r, ty, Op::Loop { init, var, count: Some(count), index: Some(index), done: None, step: g, moved: false, extra: Vec::new() }, span);
        self.unpack(r, v, &state, &tys, state.len(), false, span);
        Some(top)
    }

    /// The rest of a loop's step, `items` in turn: the state's next value.
    /// An `if` that may `break` takes what follows it into the branches
    /// that do not (each then ends the step its own way).
    fn body_seq(&mut self, g: &mut Region, items: Vec<Item>, st: &LoopState, floor: usize) -> Option<Val> {
        let Some((&first, rest)) = items.split_first() else { return self.loop_next(g, st, false, None) };
        match first {
            Item::Stmts(stmts, tail, sp) => {
                let k = stmts.iter().position(stmt_breaks);
                let Some(k) = k else {
                    if let Some(t) = tail.filter(|t| tail_breaks(t)) {
                        self.stmts_in(g, stmts, None, sp, floor, true)?;
                        let mut more = vec![Item::Expr(t)];
                        more.extend_from_slice(rest);
                        return self.body_seq(g, more, st, floor);
                    }
                    self.stmts_in(g, stmts, tail, sp, floor, true)?;
                    return self.body_seq(g, rest.to_vec(), st, floor);
                };
                self.stmts_in(g, &stmts[..k], None, sp, floor, true)?;
                match &stmts[k] {
                    Stmt::Break(_) => self.loop_next(g, st, true, None),
                    // `return e`: the loop ends, carrying `e` out
                    Stmt::Return(e, rsp) => {
                        let t = st.ret?;
                        let v = match e {
                            Some(e) => self.value_as(g, e, t)?,
                            None if t == Ty::Unit => self.emit(g, Ty::Unit, Op::Unit, *rsp),
                            None => return None,
                        };
                        self.loop_next(g, st, true, Some(v))
                    }
                    // a loop inside that can `return`: when it did, this
                    // one ends carrying what it returned; else the rest
                    Stmt::While { cond, body, span: ws } => {
                        st.ret?;
                        let (returned, value) = self.while_loop(g, cond, body, *ws, floor)??;
                        let mark = self.env.len();
                        let mut t = Region::default();
                        let tv = self.loop_next(&mut t, st, true, Some(value));
                        t.result = Some(tv?);
                        let mut f = Region::default();
                        let mut more = vec![Item::Stmts(&stmts[k + 1..], tail, sp)];
                        more.extend_from_slice(rest);
                        let fv = self.body_seq(&mut f, more, st, floor);
                        self.env.truncate(mark);
                        f.result = Some(fv?);
                        Some(self.emit(g, st.ty, Op::If { cond: returned, then: t, els: f }, *ws))
                    }
                    Stmt::Expr(e) => {
                        let mut more = vec![Item::Expr(e), Item::Stmts(&stmts[k + 1..], tail, sp)];
                        more.extend_from_slice(rest);
                        self.body_seq(g, more, st, floor)
                    }
                    _ => None,
                }
            }
            Item::Expr(e) if !tail_breaks(e) => {
                if changes_vars(e) {
                    self.effect(g, e, floor)?;
                } else {
                    self.expr(g, e)?;
                }
                self.body_seq(g, rest.to_vec(), st, floor)
            }
            Item::Expr(e) => match &e.kind {
                // (a block that breaks: its names would be seen by what
                // follows it)
                ExprKind::Block(b) => {
                    let mut inner = Vec::new();
                    b.bound_names(&mut inner);
                    // (a `for`'s own block: names of its own no one reads)
                    if !inner.is_empty() && !hidden_lets(b) {
                        self.why_not(format!("line {}:{}: a block binding names that may `break` (not covered yet)", e.span.line, e.span.col));
                        return None;
                    }
                    let mut more = vec![Item::Stmts(&b.stmts, b.tail.as_deref(), b.span)];
                    more.extend_from_slice(rest);
                    self.body_seq(g, more, st, floor)
                }
                ExprKind::If { cond, then, els } => {
                    if self.ty(cond)? != Ty::Bool {
                        return None;
                    }
                    let c = self.expr(g, cond)?;
                    let mark = self.env.len();
                    let mut t = Region::default();
                    let mut more = vec![Item::Stmts(&then.stmts, then.tail.as_deref(), then.span)];
                    more.extend_from_slice(rest);
                    let tv = self.body_seq(&mut t, more, st, floor);
                    self.env.truncate(mark);
                    t.result = Some(tv?);
                    let mut f = Region::default();
                    let mut more = match els.as_deref() {
                        None => vec![],
                        Some(Expr { kind: ExprKind::Block(b), .. }) => vec![Item::Stmts(&b.stmts, b.tail.as_deref(), b.span)],
                        Some(x @ Expr { kind: ExprKind::If { .. }, .. }) => vec![Item::Expr(x)],
                        Some(_) => return None,
                    };
                    more.extend_from_slice(rest);
                    let fv = self.body_seq(&mut f, more, st, floor);
                    self.env.truncate(mark);
                    f.result = Some(fv?);
                    Some(self.emit(g, st.ty, Op::If { cond: c, then: t, els: f }, e.span))
                }
                ExprKind::Match { scrut, arms } => {
                    let vt = self.match_on(scrut, arms, e.span)?;
                    let v = self.expr(g, scrut)?;
                    self.step_arms(g, v, vt, arms, rest, st, floor, e.span)
                }
                _ => None,
            },
        }
    }

    /// The state a step yields: the variables' values now (and whether it
    /// broke).
    /// `ret`: the value it returns (a `return`).
    fn loop_next(&mut self, g: &mut Region, st: &LoopState, broke: bool, ret: Option<Val>) -> Option<Val> {
        let mut vals = self.values_of(&st.names)?;
        if vals.iter().zip(&st.tys).any(|(v, t)| self.types[v.0 as usize] != *t) {
            return None;
        }
        let span = mimic_syntax::Span::default();
        if st.broke {
            vals.push(self.emit(g, Ty::Bool, Op::Bool(broke), span));
        }
        if let Some(t) = st.ret {
            vals.push(self.emit(g, Ty::Bool, Op::Bool(ret.is_some()), span));
            if let Some(ps) = self.ret_flat(t) {
                for (j, pt) in ps.into_iter().enumerate() {
                    let x = match ret {
                        Some(x) => self.emit(g, pt, Op::Get(x, j as u32), span),
                        None => self.zero(g, pt, span),
                    };
                    vals.push(x);
                }
            } else if t != Ty::Unit {
                let x = match ret {
                    Some(x) => x,
                    None => self.zero(g, t, span),
                };
                vals.push(x);
            }
        }
        Some(self.pack(g, vals, st.ty, span))
    }
}

/// A branch of an `if` run as a statement (see [`Lower::changed_branch`]).
#[derive(Clone, Copy)]
enum BranchOf<'e> {
    Block(&'e Block),
    Expr(&'e Expr),
}

/// Where a statement is written.
fn stmt_span(s: &Stmt) -> mimic_syntax::Span {
    match s {
        Stmt::Let { span, .. } | Stmt::Assign { span, .. } | Stmt::LetTuple { span, .. } | Stmt::LetElse { span, .. } | Stmt::Return(_, span) | Stmt::While { span, .. } | Stmt::Break(span) => *span,
        Stmt::Expr(e) => e.span,
    }
}

/// `if has(m, k) { m[k] } else { d }`: `m`, `k` and `d` (as
/// [`has_then_index`] takes them).
fn has_then_index_parts<'e>(cond: &'e Expr, then: &'e Block, els: &'e Expr) -> Option<(&'e Expr, &'e Expr, &'e Expr)> {
    let m = has_then_index(cond, then, els)?;
    let ExprKind::Call { args, .. } = &cond.kind else { return None };
    let d = match &els.kind {
        ExprKind::Block(b) if b.stmts.is_empty() => b.tail.as_deref()?,
        _ => els,
    };
    Some((m, &args[1], d))
}

/// `if has(m, k) { m[k] } else { d }`, `m` and `k` the same variables (or
/// `k` the same whole number) both times and `d` a variable or a literal:
/// `m`.
fn has_then_index<'e>(cond: &'e Expr, then: &'e Block, els: &'e Expr) -> Option<&'e Expr> {
    let ExprKind::Call { callee, args } = &cond.kind else { return None };
    let [m, k] = args.as_slice() else { return None };
    if !matches!(&callee.kind, ExprKind::Path(p) if p.len() == 1 && p[0] == "has") || !then.stmts.is_empty() {
        return None;
    }
    let ExprKind::Index { base, index } = &then.tail.as_ref()?.kind else { return None };
    let same = |a: &Expr, b: &Expr| match (&a.kind, &b.kind) {
        (ExprKind::Path(x), ExprKind::Path(y)) => x.len() == 1 && x == y,
        (ExprKind::Int(x), ExprKind::Int(y)) => x == y,
        _ => false,
    };
    let els = match &els.kind {
        ExprKind::Block(b) if b.stmts.is_empty() => b.tail.as_deref()?,
        _ => els,
    };
    let simple = matches!(&els.kind, ExprKind::Path(x) if x.len() == 1) || matches!(els.kind, ExprKind::Int(_) | ExprKind::Float(_) | ExprKind::Bool(_));
    (matches!(&m.kind, ExprKind::Path(_)) && same(m, base) && same(k, index) && simple).then_some(m)
}

/// Whether `e` is a range (`a ‥ b`): an index making a slice.
fn is_range(e: &Expr) -> bool {
    matches!(e.kind, ExprKind::Prim { prim: Prim::Range, .. })
}

/// Whether every read of `name` in the statements and tail after its `let`
/// is `≢ name` or `name[i]` (an element), outside any lambda: a slice it
/// names can then be read in place ([`Lower::view_let`]).
fn view_reads(name: &str, rest: &[Stmt], tail: Option<&Expr>) -> bool {
    let block = Block { stmts: rest.to_vec(), tail: tail.map(|t| Box::new(t.clone())), span: mimic_syntax::Span::default() };
    let is_name = |e: &Expr| matches!(&e.kind, ExprKind::Path(p) if p.len() == 1 && p[0] == name);
    let (mut all, mut ok, mut lambda) = (0usize, 0usize, false);
    block.walk(&mut |x| match &x.kind {
        ExprKind::Path(_) if is_name(x) => all += 1,
        ExprKind::Prim { prim: Prim::Len, args } if args.len() == 1 && is_name(&args[0]) => ok += 1,
        ExprKind::Index { base, index } if is_name(base) && !is_range(index) => ok += 1,
        ExprKind::Lambda { body, .. } => {
            body.walk(&mut |y| {
                if is_name(y) {
                    lambda = true;
                }
            });
        }
        _ => {}
    });
    all == ok && !lambda
}

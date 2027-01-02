//! Escape analysis: a list of numbers a function makes (a map, `⍳ n ¨ f`,
//! `xs × 2`; a list written out with numbers computed, `[x, y, x + y]`, or
//! grown by a chain of pushes and concats, made whole: [`crate::join`])
//! that nothing keeps past the call lives on the function's stack, not the
//! heap: no allocation, no reference count, no free.
//!
//! The list escapes when anything could hold it after it is gone: it is
//! what a region gives (returned, chosen by an `if`, a loop's next state),
//! it is stored (a record, `with`, a loop's state, parts handed on), it is
//! changed (`put`, `push`, `concat` onto it: a new list may be the same
//! one), or it is lent to a call or an embedded expression that gives a
//! value on the heap (which may be the list itself) or has effects (a
//! channel's send keeps what it is given). What is left only reads it: its
//! length, its elements, a map or a reduction over it, a pure call giving a
//! number, a truth value or a value in registers.
//!
//! The list's stack block is laid out as a list on the heap is (the same
//! header, its count "immortal": never counted, never freed), so every
//! other rule (moves, drops, retains) stays as it is and costs nothing on
//! it. The block holds a number of elements known when compiling (`⍳ 25`,
//! the length of another such list; [`SHORT`] when the length is known
//! only when running); the length is checked when running, and a longer
//! list is made on the heap as before. So the placement only needs the
//! list not to escape; the length is a guess.
//!
//! A function in a cycle of the call graph (`Hints::in_cycle`) keeps none:
//! each of its frames would hold its blocks.

use crate::index::{Index, Kind, User};
use crate::{Function, Op, Piece, Region, Tree, Ty, Val};
use mimic_check::types::{El, Ty as C};
use mimic_syntax::ast::{Expr, ExprKind};
use mimic_syntax::glyphs::Prim;
use std::collections::HashMap;

/// The header of a list (count, kind, rank, length, descriptor), in bytes.
pub const HEADER: u64 = 32;

/// The elements a stack block holds for a list whose length is known only
/// when running (`⍳ n ¨ f`): a short one lives there, a longer one on the
/// heap.
pub const SHORT: u64 = 256;

/// What [`function`] asks of the code generator. Each is a question only:
/// asked again, it gives the same answer and changes nothing (with
/// MIMIC_IR_VERIFY=1 each is asked twice, the old walk checking the index).
pub trait Effects {
    /// A user function free of effects.
    fn pure_fn(&mut self, f: mimic_check::FnId) -> bool;
    /// An embedded expression free of effects (`ctx` as [`Op::Embed`]'s).
    fn pure_expr(&mut self, ctx: u32, e: &Expr) -> bool;
    /// The call at `site` (`ctx` as [`Op::Call`]'s) only borrows its
    /// argument `i`: whatever it gives, it keeps nothing of it.
    fn lends(&mut self, _ctx: u32, _site: usize, _i: usize) -> bool {
        false
    }
    /// The block a caller may provide for what the call at `site` gives
    /// ([`Function::ret_block`] of the callee).
    fn ret_block(&mut self, _ctx: u32, _site: usize) -> Option<u64> {
        None
    }
    /// Whether a loop over a record of type `tid` keeps its fields in
    /// registers on this target ([`crate::Hints::reg_record`]).
    fn reg_record(&mut self, _tid: usize) -> bool {
        false
    }
}

/// Places on the stack the lists of `f` that do not escape, `budget` bytes
/// at most in all (their headers included), and records them in
/// [`Function::stack`].
pub fn function(f: &mut Function, budget: u64, fx: &mut dyn Effects) {
    let mut consts: HashMap<Val, i64> = HashMap::new();
    let mut cands: Vec<(Val, u64)> = Vec::new();
    collect(&f.body, &mut consts, &mut cands, fx);
    let ix = Index::new(&f.body, f.values);
    let mut used = 0u64;
    let mut stack = Vec::new();
    for &(v, n) in &cands {
        let line = ix.insts.get(ix.def(v) as usize).map_or(0, |i| i.span.line);
        let bytes = HEADER + n * 8;
        if n == 0 || used + bytes > budget {
            continue;
        }
        // (the values it flows on to: a loop it starts, kept in registers)
        let mut flows = vec![v];
        let mut k = 0;
        let mut ok = Ok(());
        while k < flows.len() && ok.is_ok() {
            // (checked against the walk of the whole function with
            // MIMIC_IR_VERIFY=1, the golden tests: a difference stops the
            // build, as a failed check of the IR does with the switch; not
            // in every debug build of the compiler, which the walk would
            // slow. The walk asks `fx` the same questions again: they are
            // questions only, see `Effects`)
            let walked = crate::verify_each().1.then(|| flows.clone());
            ok = stays_at(&ix, flows[k], fx, &mut flows, true);
            if let Some(mut walked) = walked {
                let was = stays(&f.body, flows[k], fx, &mut walked, true);
                assert_eq!((was, &walked), (ok, &flows), "internal compiler error: escape: the index and the walk disagree on {} in `{}`", flows[k], f.name);
            }
            k += 1;
        }
        match ok {
            Ok(()) => {
                used += bytes;
                stack.push((v, n));
                if crate::why() {
                    eprintln!("mimic: IR: the list of line {line} in `{}` lives on its stack (room for {n})", f.name);
                }
            }
            // (the list the function gives: said below, where its caller
            // may provide a block)
            Err(why) => {
                if crate::why() && f.body.result != Some(v) {
                    eprintln!("mimic: IR: the list of line {line} in `{}` stays on the heap: {why}", f.name);
                }
            }
        }
    }
    // the list the function gives, read by nothing else: made in a block
    // its caller provides, when it does
    let mut ret_block = None;
    let given = f.body.result.filter(|_| matches!(f.ret, Ty::List(C::Arr(El::I64 | El::F64, 0)))).and_then(|r| cands.iter().find(|c| c.0 == r).copied());
    if let Some((r, n)) = given {
        let res = if n == 0 || HEADER + n * 8 > budget { Err("too long for a block") } else { stays_at(&ix, r, fx, &mut Vec::new(), false) };
        match res {
            Ok(()) => {
                ret_block = Some((r, n));
                if crate::why() {
                    eprintln!("mimic: IR: the list `{}` gives is made in its caller's block where the caller keeps it (room for {n}), else on the heap", f.name);
                }
            }
            Err(why) => {
                if crate::why() {
                    eprintln!("mimic: IR: the list `{}` gives stays on the heap: {why}", f.name);
                }
            }
        }
    }
    drop(ix);
    f.stack = stack;
    f.ret_block = ret_block;
}

/// The maps of numbers, in order, each with the elements its block would
/// hold: its length when known when compiling (a later one may read an
/// earlier one: its length is the earlier one's), else [`SHORT`].
fn collect(r: &Region, consts: &mut HashMap<Val, i64>, out: &mut Vec<(Val, u64)>, fx: &mut dyn Effects) {
    for i in &r.insts {
        match &i.op {
            Op::Int(n) => {
                consts.insert(i.dst, *n);
            }
            // (a `for` loop's count: `b max a - a` of numbers written)
            Op::Bin(op, a, b) if consts.contains_key(a) && consts.contains_key(b) => {
                use mimic_syntax::ast::BinOp;
                let (x, y) = (consts[a], consts[b]);
                let v = match op {
                    BinOp::Add => x.checked_add(y),
                    BinOp::Sub => x.checked_sub(y),
                    BinOp::Mul => x.checked_mul(y),
                    BinOp::Max => Some(x.max(y)),
                    BinOp::Min => Some(x.min(y)),
                    _ => None,
                };
                if let Some(v) = v {
                    consts.insert(i.dst, v);
                }
            }
            // (of bytes too: the code generator's, a byte each, a block
            // of the same size holds them)
            Op::Map(t) if matches!(i.ty, Ty::List(C::Arr(El::I64 | El::F64 | El::U8, 0))) => {
                let known: HashMap<Val, u64> = out.iter().copied().collect();
                out.push((i.dst, tree_len(t, consts, &known).unwrap_or(SHORT)));
            }
            // a list made whole of numbers and lists (written out, grown by
            // a chain of pushes, concats): its length when every piece's is
            // known when compiling
            // a list grown by a counted loop keeping it in registers, from
            // a list made here: the loop's own block, room for its first
            // length and every step's pushes (when the count is known when
            // compiling; else a guess, checked when running)
            Op::Loop { init, var, count: Some(c), done, step, moved: true, extra, .. }
                if extra.is_empty() && i.ty == Ty::List(C::Arr(El::I64, 0)) && crate::list_in_registers(*var, i.ty, done.as_ref(), step) =>
            {
                let first = r.insts.iter().find(|d| d.dst == *init).and_then(|d| match (&d.op, d.ty) {
                    (_, Ty::Agg(t)) => crate::short_list(t).filter(|s| s.0 == El::I64).map(|s| s.1 as u64),
                    (Op::Map(_) | Op::Join(_), Ty::List(C::Arr(El::I64, 0))) => out.iter().find(|o| o.0 == *init).map(|o| o.1),
                    _ => None,
                });
                if let (Some(first), Some(g)) = (first, crate::loop_growth(*var, step)) {
                    let n = consts.get(c).and_then(|&c| u64::try_from(c).ok()).map_or(SHORT, |c| first.saturating_add(g.saturating_mul(c)));
                    out.push((i.dst, n));
                }
            }
            // a loop keeping a record in registers: its list taken out of
            // the record when it starts, copied into the loop's own block
            // (room for the record's list, when the record is made here,
            // and for every step's pushes, when the count is known when
            // compiling; a list grown otherwise keeps the heap, where it
            // grows without being copied out of a block first)
            Op::Loop { init, var, count, done, step, moved: true, extra, .. } if extra.is_empty() && rec_loop(i.ty, *var, done.as_ref(), step, fx).is_some() => {
                let known: HashMap<Val, u64> = out.iter().copied().collect();
                let first = r.insts.iter().find(|d| d.dst == *init).and_then(|d| match &d.op {
                    Op::Record { fields, .. } => fields.iter().filter_map(|x| known.get(x)).max().copied(),
                    _ => None,
                });
                let steps = count.and_then(|c| consts.get(&c)).and_then(|&c| u64::try_from(c).ok());
                let room = match (rec_growth(step), done) {
                    (Some(0), None) => first.or(Some(SHORT)),
                    (Some(0), Some(d)) => rec_growth(d).filter(|&g| g == 0).and(first.or(Some(SHORT))),
                    (Some(g), None) => first.zip(steps).map(|(f, c)| f.saturating_add(g.saturating_mul(c))),
                    _ => None,
                };
                if let Some(n) = room.filter(|&n| n <= 1 << 16) {
                    out.push((i.dst, n));
                }
            }
            // a list a call makes and gives, into a block of this function
            // when it stays here (the callee's own, Function::ret_block)
            Op::Call { site, ctx, views, .. } if views.is_empty() && matches!(i.ty, Ty::List(C::Arr(El::I64 | El::F64, 0))) => {
                if let Some(n) = fx.ret_block(*ctx, *site) {
                    out.push((i.dst, n));
                }
            }
            // (not one made in a list handed over to it, Piece::Own)
            Op::Join(ps) if !ps.is_empty() && matches!(i.ty, Ty::List(C::Arr(El::I64 | El::F64, 0))) && !ps.iter().any(|p| matches!(p, Piece::Own(_))) => {
                let known: HashMap<Val, u64> = out.iter().copied().collect();
                let len = ps.iter().try_fold(0u64, |n, p| match p {
                    Piece::Num(_) => Some(n + 1),
                    Piece::Whole(v) => known.get(v).map(|k| n + k),
                    Piece::Take(..) | Piece::Drop(..) | Piece::Map(_) | Piece::Part(..) | Piece::Own(_) => None,
                });
                out.push((i.dst, len.unwrap_or(SHORT)));
            }
            _ => {}
        }
        for g in i.op.regions() {
            collect(g, consts, out, fx);
        }
    }
}

/// The length a map of `t` gives, when known (every list in it is of one
/// length, or the program stops: any one known is the length).
fn tree_len(t: &Tree, consts: &HashMap<Val, i64>, known: &HashMap<Val, u64>) -> Option<u64> {
    match t {
        Tree::Iota(n) => consts.get(n).and_then(|&n| u64::try_from(n).ok()),
        Tree::Leaf(v, _) => known.get(v).copied(),
        Tree::Bin(_, a, b) => tree_len(a, consts, known).or_else(|| tree_len(b, consts, known)),
        Tree::Un(_, a) | Tree::Narrow(_, a) => tree_len(a, consts, known),
        // SAFETY: the syntax tree lives as long as the compile
        Tree::Ast { expr, .. } => expr_len(unsafe { &**expr }),
        Tree::Scalar(_) | Tree::Int(_) | Tree::Float(_) => None,
    }
}

/// The length of a list expression written with a literal length:
/// `⍳ 25`, `⍳ 25 ¨ f`, `(⍳ 81) × 2`.
pub fn expr_len(e: &Expr) -> Option<u64> {
    match &e.kind {
        ExprKind::Prim { prim: Prim::Iota, args } if args.len() == 1 => match args[0].kind {
            ExprKind::Int(n) => u64::try_from(n).ok(),
            _ => None,
        },
        ExprKind::Prim { prim: Prim::Each, args } if !args.is_empty() => expr_len(&args[0]),
        ExprKind::Binary { lhs, rhs, .. } => expr_len(lhs).or_else(|| expr_len(rhs)),
        ExprKind::Unary { expr, .. } => expr_len(expr),
        ExprKind::Array(xs) if !xs.is_empty() && xs.iter().all(|x| matches!(x.kind, ExprKind::Int(_) | ExprKind::Float(_))) => Some(xs.len() as u64),
        _ => None,
    }
}

/// A value nothing can keep: a number, a truth value, nothing, or numbers
/// in registers.
fn plain(t: Ty) -> bool {
    matches!(t, Ty::I64 | Ty::F64 | Ty::Bool | Ty::Int(_) | Ty::F32 | Ty::Cplx(_) | Ty::Unit | Ty::Agg(_))
}

/// [`stays`] over the function's [`Index`]: only the places reading `v`
/// are looked at, in the order the walk meets them (so the reason given is
/// the same), where the walk looked at every instruction for each value.
/// What a region yields is read where the region starts: the function's
/// body (an error when `given`) or a loop's region gives it back, an `if`'s
/// branch hands it on to the `if`'s value.
fn stays_at(ix: &Index, v: Val, fx: &mut dyn Effects, flows: &mut Vec<Val>, given: bool) -> Result<(), &'static str> {
    let mut last = None;
    for &u in ix.users(v) {
        match u {
            User::Result(g) => {
                let info = &ix.regions[g as usize];
                match info.kind {
                    Kind::Body if !given => {}
                    Kind::Body | Kind::Done | Kind::Step => return Err(GIVEN_BACK),
                    Kind::Then | Kind::Else => {
                        let d = ix.insts[info.owner as usize].dst;
                        if !flows.contains(&d) {
                            flows.push(d);
                        }
                    }
                }
            }
            User::Inst(k) => {
                // (an instruction reading it twice is looked at once)
                if last.replace(k) == Some(k) {
                    continue;
                }
                let r = ix.regions[ix.region_of[k as usize] as usize].region;
                if let Some(why) = use_escapes(r, ix.insts[k as usize], v, fx, flows) {
                    return Err(why);
                }
            }
        }
    }
    Ok(())
}

/// Why a value given back by a region escapes.
const GIVEN_BACK: &str = "it is given back (returned, chosen by an `if`, a loop's state)";

/// Whether every use of `v` in `r` (its regions included) only reads it;
/// else what may keep it.
/// `flows`: where `v` goes on, each to be asked in turn: the loop it
/// starts when that keeps it in registers (the loop gives it, or a list
/// grown from it in place), the `if` a branch of which gives it. `given`:
/// whether `r` giving `v` lets it go (a function's body, a loop's step);
/// not for a branch, whose `if` is asked instead.
/// (The walk [`stays_at`] is checked against.)
fn stays(r: &Region, v: Val, fx: &mut dyn Effects, flows: &mut Vec<Val>, given: bool) -> Result<(), &'static str> {
    if given && r.result == Some(v) {
        return Err(GIVEN_BACK);
    }
    for i in &r.insts {
        if i.op.reads(v)
            && let Some(why) = use_escapes(r, i, v, fx, flows)
        {
            return Err(why);
        }
        match &i.op {
            Op::If { then, els, .. } => {
                for g in [then, els] {
                    if g.result == Some(v) && !flows.contains(&i.dst) {
                        flows.push(i.dst);
                    }
                    stays(g, v, fx, flows, false)?;
                }
            }
            op => {
                for g in op.regions() {
                    stays(g, v, fx, flows, true)?;
                }
            }
        }
    }
    Ok(())
}

/// Why `v`'s use by `i` (in region `r`) may keep it, if it may; the values
/// it flows on to (to be asked in turn) added to `flows`.
fn use_escapes(r: &Region, i: &crate::Inst, v: Val, fx: &mut dyn Effects, flows: &mut Vec<Val>) -> Option<&'static str> {
    match &i.op {
        Op::Len(_) | Op::Drop(_) | Op::Join(_) => None,
        Op::Index(b, ..) => (*b != v).then_some("it is used as an index"),
        Op::Concat { list, .. } => (*list == v).then_some("it is grown by `concat`"),
        Op::Map(t) | Op::Reduce(_, t, _) => (!tree_pure(t, v, fx)).then_some("a map over it has effects"),
        Op::Embed { expr, ctx, .. } => (!(plain(i.ty) && fx.pure_expr(*ctx, unsafe { &**expr }))).then_some("it is lent to an expression the old path compiles that may keep it"),
        // (a pure callee giving a number keeps nothing; else each
        // argument it is must be one the callee only borrows)
        Op::Call { site, callee, args, takes, ctx, .. } => {
            let lent = (0..args.len()).filter(|&k| args[k] == v).all(|k| !takes.get(k).copied().unwrap_or(true) && fx.lends(*ctx, *site, k));
            (!(lent || plain(i.ty) && fx.pure_fn(*callee))).then_some(if plain(i.ty) { "it is lent to a call with effects that may keep it" } else { "it is lent to a call giving a list or a record that may keep it" })
        }
        Op::Push { .. } => Some("it is grown by `push`"),
        Op::Put { .. } => Some("it is changed by `put`"),
        Op::Loop { init, var, done, step, moved: true, extra, .. } if *init == v && extra.is_empty() && crate::list_in_registers(*var, i.ty, done.as_ref(), step) => {
            flows.push(i.dst);
            None
        }
        Op::Loop { .. } => Some("it starts a loop's state"),
        // (a record only starting a loop keeping it in registers:
        // the loop takes its lists out and copies them, `v` is read
        // by nothing after)
        Op::Record { .. } if seeds_loop(r, i.dst, fx) => None,
        // (a field of a record that does not escape: what it gives
        // asked in turn)
        Op::Field { base, .. } if *base == v => {
            if !plain(i.ty) {
                flows.push(i.dst);
            }
            None
        }
        Op::Record { .. } | Op::With { .. } | Op::Pack { .. } | Op::Make(_) => Some("it is stored"),
        _ => Some("it is used where it may be kept"),
    }
}

/// The record type of a loop over a record (of type `ty`, its state
/// `var`) that the code generator keeps in registers
/// ([`crate::record_in_registers`]) and whose regions keep nothing of it:
/// each expression they leave to the old path pure and giving a value in
/// registers (else one could be given the record put together, and keep
/// its list).
fn rec_loop(ty: Ty, var: Val, done: Option<&Region>, step: &Region, fx: &mut dyn Effects) -> Option<usize> {
    let Ty::Rec(C::Obj(t)) = ty else { return None };
    let tid = mimic_check::types::obj_tid(t);
    if !(crate::reg_loops().1 && fx.reg_record(tid) && crate::record_in_registers(var, ty, done, step)) {
        return None;
    }
    fn keeps_nothing(r: &Region, fx: &mut dyn Effects) -> bool {
        r.insts.iter().all(|i| match &i.op {
            Op::Embed { expr, ctx, .. } => plain(i.ty) && fx.pure_expr(*ctx, unsafe { &**expr }),
            op => op.regions().into_iter().all(|g| keeps_nothing(g, fx)),
        })
    }
    (done.is_none_or(|d| keeps_nothing(d, fx)) && keeps_nothing(step, fx)).then_some(tid)
}

/// How many numbers a step of a loop over a record kept in registers adds
/// to its lists at most: the pushes of its `with`s, in every branch (None:
/// a `concat`, or a loop of its own, adds a number not known here).
fn rec_growth(r: &Region) -> Option<u64> {
    let mut n = 0u64;
    for i in &r.insts {
        match &i.op {
            Op::With { changes, .. } => {
                for c in changes.iter().flat_map(|(_, cs)| cs) {
                    match c {
                        crate::Change::Put(..) => {}
                        crate::Change::Push(_) => n += 1,
                        _ => return None,
                    }
                }
            }
            Op::Loop { .. } => return None,
            op => {
                for g in op.regions() {
                    n += rec_growth(g)?;
                }
            }
        }
    }
    Some(n)
}

/// Whether the record `rec` made in `r` only starts a loop keeping it in
/// registers ([`rec_loop`]), handed over: read by nothing else, the loop
/// takes its lists out of it when it starts (each copied, or taken when
/// held once) and it is gone.
fn seeds_loop(r: &Region, rec: Val, fx: &mut dyn Effects) -> bool {
    if r.result == Some(rec) {
        return false;
    }
    let mut seeds = false;
    for i in &r.insts {
        let used = i.op.mentions(rec);
        if !used {
            continue;
        }
        match &i.op {
            Op::Loop { init, var, count, done, step, moved: true, extra, .. } if *init == rec && *count != Some(rec) && extra.is_empty() && !seeds && !done.as_ref().is_some_and(|d| d.mentions(rec)) && !step.mentions(rec) => {
                if rec_loop(i.ty, *var, done.as_ref(), step, fx).is_none() {
                    return false;
                }
                seeds = true;
            }
            _ => return false,
        }
    }
    seeds
}

/// A map's elements computed by the old path from syntax that reads `v`
/// are pure (they give numbers; nothing else may keep it).
fn tree_pure(t: &Tree, v: Val, fx: &mut dyn Effects) -> bool {
    match t {
        Tree::Ast { expr, uses, ctx, .. } => !uses.iter().any(|u| u.1 == v) || fx.pure_expr(*ctx, unsafe { &**expr }),
        Tree::Bin(_, a, b) => tree_pure(a, v, fx) && tree_pure(b, v, fx),
        Tree::Un(_, a) | Tree::Narrow(_, a) => tree_pure(a, v, fx),
        _ => true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Inst;
    use mimic_syntax::ast::BinOp;

    fn inst(dst: u32, ty: Ty, op: Op) -> Inst {
        Inst { dst: Val(dst), ty, op, span: Default::default() }
    }

    fn list() -> Ty {
        Ty::List(C::Arr(El::I64, 0))
    }

    struct Pure;
    impl Effects for Pure {
        fn pure_fn(&mut self, _: mimic_check::FnId) -> bool {
            true
        }
        fn pure_expr(&mut self, _: u32, _: &Expr) -> bool {
            true
        }
    }

    /// `%0 = 25; %1 = map ⍳%0; then`, the function giving `result`.
    fn func(then: Vec<Inst>, result: u32, ret: Ty) -> Function {
        let mut insts = vec![inst(0, Ty::I64, Op::Int(25)), inst(1, list(), Op::Map(Tree::Iota(Val(0))))];
        insts.extend(then);
        Function { name: "t".into(), params: vec![], ret, body: Region { insts, result: Some(Val(result)) }, values: 10, inlined: Vec::new(), stack: Vec::new(), ret_block: None }
    }

    #[test]
    fn a_list_only_read_lives_on_the_stack() {
        let mut f = func(
            vec![
                inst(2, Ty::I64, Op::Reduce(Prim::Sum, Tree::Leaf(Val(1), El::I64), El::I64)),
                inst(3, Ty::I64, Op::Len(Val(1))),
                inst(4, Ty::I64, Op::Index(Val(1), Val(0), El::I64, false)),
                inst(5, Ty::I64, Op::Bin(BinOp::Add, Val(2), Val(3))),
                inst(6, Ty::Unit, Op::Drop(Val(1))),
            ],
            5,
            Ty::I64,
        );
        function(&mut f, 64 << 10, &mut Pure);
        assert_eq!(f.stack, vec![(Val(1), 25)]);
    }

    #[test]
    fn a_list_given_back_or_stored_stays_on_the_heap() {
        let mut f = func(vec![], 1, list());
        function(&mut f, 64 << 10, &mut Pure);
        assert!(f.stack.is_empty());
        let mut f = func(vec![inst(2, Ty::Rec(C::Obj(0)), Op::Record { tid: 0, var: None, fields: vec![Val(1)], moves: vec![true] })], 2, Ty::Rec(C::Obj(0)));
        function(&mut f, 64 << 10, &mut Pure);
        assert!(f.stack.is_empty());
        let mut f = func(vec![inst(2, Ty::I64, Op::Int(7)), inst(3, list(), Op::Push { list: Val(1), value: Val(2), moved: true })], 3, list());
        function(&mut f, 64 << 10, &mut Pure);
        assert!(f.stack.is_empty());
    }

    #[test]
    fn a_list_made_whole_of_numbers_lives_on_the_stack_unless_given_back() {
        let join = |n: u32| Op::Join((0..n).map(|_| Piece::Num(Val(0))).collect());
        let mut f = func(vec![inst(2, list(), join(3)), inst(3, Ty::I64, Op::Len(Val(2))), inst(4, Ty::Unit, Op::Drop(Val(2)))], 3, Ty::I64);
        function(&mut f, 64 << 10, &mut Pure);
        assert!(f.stack.contains(&(Val(2), 3)));
        // (a list of the map's length and two numbers: 27)
        let mut f = func(vec![inst(2, list(), Op::Join(vec![Piece::Whole(Val(1)), Piece::Num(Val(0)), Piece::Num(Val(0))])), inst(3, Ty::I64, Op::Len(Val(2)))], 3, Ty::I64);
        function(&mut f, 64 << 10, &mut Pure);
        assert!(f.stack.contains(&(Val(2), 27)));
        let mut f = func(vec![inst(2, list(), join(3))], 2, list());
        function(&mut f, 64 << 10, &mut Pure);
        assert!(!f.stack.iter().any(|s| s.0 == Val(2)));
    }

    #[test]
    fn a_list_grown_by_a_counted_loop_lives_on_the_stack_unless_given_back() {
        // %2 = loop %3 = %1, %0 times { %5 = push move %3, %4 }, read after
        let step = Region { insts: vec![inst(4, Ty::I64, Op::Len(Val(3))), inst(5, list(), Op::Push { list: Val(3), value: Val(4), moved: true })], result: Some(Val(5)) };
        let lp = Op::Loop { init: Val(1), var: Val(3), count: Some(Val(0)), index: None, done: None, step, moved: true, extra: vec![] };
        let mut f = func(vec![inst(2, list(), lp.clone()), inst(6, Ty::I64, Op::Len(Val(2)))], 6, Ty::I64);
        function(&mut f, 64 << 10, &mut Pure);
        // (the map's 25, and 25 steps' pushes after them)
        assert!(f.stack.contains(&(Val(1), 25)));
        assert!(f.stack.contains(&(Val(2), 50)));
        let mut f = func(vec![inst(2, list(), lp)], 2, list());
        function(&mut f, 64 << 10, &mut Pure);
        assert!(f.stack.is_empty());
    }

    #[test]
    fn the_index_and_the_walk_agree_on_every_value() {
        let then = Region { insts: vec![], result: Some(Val(1)) };
        let els = Region { insts: vec![inst(3, list(), Op::Join(vec![Piece::Num(Val(0)), Piece::Whole(Val(1))]))], result: Some(Val(3)) };
        let iff = Op::If { cond: Val(2), then, els };
        let step = Region { insts: vec![inst(7, Ty::I64, Op::Len(Val(6))), inst(8, list(), Op::Push { list: Val(6), value: Val(7), moved: true })], result: Some(Val(8)) };
        let lp = Op::Loop { init: Val(4), var: Val(6), count: Some(Val(0)), index: None, done: None, step, moved: true, extra: vec![] };
        for result in [5, 4, 9] {
            let f = func(vec![inst(2, Ty::Bool, Op::Bool(true)), inst(4, list(), iff.clone()), inst(5, Ty::I64, Op::Len(Val(4))), inst(9, list(), lp.clone())], result, list());
            let ix = Index::new(&f.body, f.values);
            for v in 0..f.values {
                for given in [true, false] {
                    let (mut a, mut b) = (vec![Val(v)], vec![Val(v)]);
                    assert_eq!(stays_at(&ix, Val(v), &mut Pure, &mut a, given), stays(&f.body, Val(v), &mut Pure, &mut b, given), "%{v}");
                    assert_eq!(a, b, "%{v}");
                }
            }
        }
    }

    #[test]
    fn a_list_an_if_gives_lives_on_the_stack_when_the_if_stays() {
        let then = Region { insts: vec![], result: Some(Val(1)) };
        let els = Region { insts: vec![inst(3, list(), Op::Join(vec![Piece::Num(Val(0))]))], result: Some(Val(3)) };
        let cond = inst(2, Ty::Bool, Op::Bool(true));
        let iff = Op::If { cond: Val(2), then, els };
        let mut f = func(vec![cond.clone(), inst(4, list(), iff.clone()), inst(5, Ty::I64, Op::Len(Val(4)))], 5, Ty::I64);
        function(&mut f, 64 << 10, &mut Pure);
        assert!(f.stack.contains(&(Val(1), 25)) && f.stack.contains(&(Val(3), 1)));
        let mut f = func(vec![cond, inst(4, list(), iff)], 4, list());
        function(&mut f, 64 << 10, &mut Pure);
        assert!(f.stack.is_empty());
    }

    #[test]
    fn a_list_lent_to_a_call_that_only_borrows_it_lives_on_the_stack() {
        struct Lends;
        impl Effects for Lends {
            fn pure_fn(&mut self, _: mimic_check::FnId) -> bool {
                false
            }
            fn pure_expr(&mut self, _: u32, _: &Expr) -> bool {
                false
            }
            fn lends(&mut self, _: u32, _: usize, i: usize) -> bool {
                i == 0
            }
        }
        let call = |takes: bool| Op::Call { site: 0, callee: 0, args: vec![Val(1), Val(1)], takes: vec![takes, false], moves: vec![false, false], ctx: 0, views: Vec::new() };
        // (lent as its first argument alone, which the callee borrows)
        let one = Op::Call { site: 0, callee: 0, args: vec![Val(1)], takes: vec![false], moves: vec![false], ctx: 0, views: Vec::new() };
        let mut f = func(vec![inst(2, list(), one)], 2, list());
        function(&mut f, 64 << 10, &mut Lends);
        assert_eq!(f.stack, vec![(Val(1), 25)]);
        // (also its second, which the callee may keep; or taken over)
        let mut f = func(vec![inst(2, list(), call(false))], 2, list());
        function(&mut f, 64 << 10, &mut Lends);
        assert!(f.stack.is_empty());
        let one = Op::Call { site: 0, callee: 0, args: vec![Val(1)], takes: vec![true], moves: vec![true], ctx: 0, views: Vec::new() };
        let mut f = func(vec![inst(2, list(), one)], 2, list());
        function(&mut f, 64 << 10, &mut Lends);
        assert!(f.stack.is_empty());
    }

    #[test]
    fn a_list_only_given_back_is_made_in_the_callers_block() {
        let mut f = func(vec![inst(2, Ty::I64, Op::Len(Val(1)))], 1, list());
        function(&mut f, 64 << 10, &mut Pure);
        assert!(f.stack.is_empty());
        assert_eq!(f.ret_block, Some((Val(1), 25)));
        // (kept besides: stored in a record)
        let mut f = func(vec![inst(2, Ty::Rec(C::Obj(0)), Op::Record { tid: 0, var: None, fields: vec![Val(1)], moves: vec![false] })], 1, list());
        function(&mut f, 64 << 10, &mut Pure);
        assert_eq!(f.ret_block, None);
    }

    #[test]
    fn a_list_a_call_gives_lives_in_a_block_of_the_caller() {
        struct Gives;
        impl Effects for Gives {
            fn pure_fn(&mut self, _: mimic_check::FnId) -> bool {
                true
            }
            fn pure_expr(&mut self, _: u32, _: &Expr) -> bool {
                true
            }
            fn ret_block(&mut self, _: u32, _: usize) -> Option<u64> {
                Some(64)
            }
        }
        let call = Op::Call { site: 0, callee: 0, args: vec![], takes: vec![], moves: vec![], ctx: 0, views: Vec::new() };
        let mut f = func(vec![inst(2, list(), call.clone()), inst(3, Ty::I64, Op::Len(Val(2)))], 3, Ty::I64);
        function(&mut f, 64 << 10, &mut Gives);
        assert!(f.stack.contains(&(Val(2), 64)));
        // (given back in turn: the caller's caller's block)
        let mut f = func(vec![inst(2, list(), call)], 2, list());
        function(&mut f, 64 << 10, &mut Gives);
        assert!(!f.stack.iter().any(|s| s.0 == Val(2)));
        assert_eq!(f.ret_block, Some((Val(2), 64)));
    }

    #[test]
    fn a_list_too_big_for_the_budget_stays_on_the_heap() {
        let mut f = func(vec![inst(2, Ty::I64, Op::Len(Val(1)))], 2, Ty::I64);
        function(&mut f, HEADER + 24 * 8, &mut Pure);
        assert!(f.stack.is_empty());
        function(&mut f, HEADER + 25 * 8, &mut Pure);
        assert_eq!(f.stack, vec![(Val(1), 25)]);
    }

    #[test]
    fn a_list_lent_to_a_call_with_effects_stays_on_the_heap() {
        struct Impure;
        impl Effects for Impure {
            fn pure_fn(&mut self, _: mimic_check::FnId) -> bool {
                false
            }
            fn pure_expr(&mut self, _: u32, _: &Expr) -> bool {
                false
            }
        }
        let call = Op::Call { site: 0, callee: 0, args: vec![Val(1)], takes: vec![false], moves: vec![false], ctx: 0, views: Vec::new() };
        let mut f = func(vec![inst(2, Ty::I64, call.clone())], 2, Ty::I64);
        function(&mut f, 64 << 10, &mut Impure);
        assert!(f.stack.is_empty());
        function(&mut f, 64 << 10, &mut Pure);
        assert_eq!(f.stack, vec![(Val(1), 25)]);
        // (a call giving a list may give this one back)
        let mut f = func(vec![inst(2, list(), call)], 2, list());
        function(&mut f, 64 << 10, &mut Pure);
        assert!(f.stack.is_empty());
    }
}

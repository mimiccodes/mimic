//! A function calling itself last with a list of i64 it changes (`merge`'s
//! `push(out, a[i])`, insertion sort's `put(xs, j + 1, xs[j])`, a
//! generator's `push(acc, y)`): the list kept in registers through the
//! calls, as a loop over one keeps it (`Cg::reg_lists`).
//!
//! Each call read the list's header back, checked its count and its room
//! (and the store of its new length kept the other lists' headers from
//! being read once): a quarter of merge sort's instructions. Here the
//! function makes the list held once and of i64 when it takes it, then
//! calls a version of itself (`.regs`) that is handed the list's length and
//! room as numbers; that version calls itself with them, which LLVM makes a
//! loop. The length is written back into the header where the list leaves
//! (the value the function gives).

use super::*;
use mimic_ir::{Function, Op, Region, Val};
use std::collections::HashSet;

impl<'ctx> Cg<'ctx, '_> {
    /// The parameter of `f` (the function being compiled, as `key`) whose
    /// list can stay in registers, if one can: a list of i64 taken over,
    /// only measured, read, and changed by `push`/`put`/`concat` handed it
    /// at its last use, each change's list the next one's, ending in a call
    /// of the same version of the function last (as that parameter) or
    /// given back; at least one change and one such call. Nothing else
    /// sees it, so it stays held once.
    pub(crate) fn regs_choose(&self, f: &Function, key: &Key) -> Option<usize> {
        if !matches!(self.cur_kind, Kind::Plain | Kind::Seq) || self.parts_mode || self.chars_mode.is_some() {
            return None;
        }
        let list = mimic_ir::Ty::List(Ty::Arr(El::I64, 0));
        for n in 0..f.params.len() {
            if f.params[n].1 != list {
                continue;
            }
            // (taken at the top, once)
            let takes: Vec<Val> = f.body.insts.iter().filter(|i| matches!(i.op, Op::Take(m) if m as usize == n)).map(|i| i.dst).collect();
            let [v0] = takes[..] else { continue };
            let mut tracked = HashSet::from([v0]);
            let (mut changes, mut calls) = (0, 0);
            if self.regs_ok(key, n, &f.body, &mut tracked, &mut changes, &mut calls) && changes > 0 && calls > 0 {
                return Some(n);
            }
        }
        None
    }

    #[allow(clippy::too_many_arguments)]
    fn regs_ok(&self, key: &Key, n: usize, r: &Region, tracked: &mut HashSet<Val>, changes: &mut usize, calls: &mut usize) -> bool {
        let is = |t: &HashSet<Val>, v: &Val| t.contains(v);
        for (at, i) in r.insts.iter().enumerate() {
            match &i.op {
                Op::Take(_) | Op::Len(_) => {}
                Op::Index(_, k, _, _) if !is(tracked, k) => {}
                Op::Put { list, index, value, moved: true } if is(tracked, list) => {
                    if is(tracked, index) || is(tracked, value) {
                        return false;
                    }
                    tracked.insert(i.dst);
                    *changes += 1;
                }
                Op::Push { list, value, moved: true } | Op::Concat { list, value, moved: true } if is(tracked, list) => {
                    if is(tracked, value) {
                        return false;
                    }
                    tracked.insert(i.dst);
                    *changes += 1;
                }
                Op::Call { site, callee, args, ctx, .. } if args.iter().any(|a| is(tracked, a)) => {
                    // this version of the function, last, the list its own
                    let same = *ctx == 0 && *callee == key.0 && self.cur_spec.as_ref().and_then(|s| s.calls.get(site)) == Some(key);
                    let only = args.iter().enumerate().all(|(j, a)| (j == n) == is(tracked, a));
                    let last = at + 1 == r.insts.len() && r.result == Some(i.dst);
                    let plain = !self.fj.kinds.contains_key(site) && matches!(self.kind_for(*callee), Kind::Plain | Kind::Seq) && self.kind_for(*callee) == self.cur_kind;
                    let converts = self.cur_spec.as_ref().is_some_and(|s| (0..args.len()).any(|j| s.converts.contains(&(*site, j))));
                    if !(same && only && last && plain) || converts {
                        return false;
                    }
                    *calls += 1;
                }
                Op::If { cond, then, els } if !is(tracked, cond) => {
                    let mut t1 = tracked.clone();
                    let mut t2 = tracked.clone();
                    if !self.regs_ok(key, n, then, &mut t1, changes, calls) || !self.regs_ok(key, n, els, &mut t2, changes, calls) {
                        return false;
                    }
                    // (what an `if` gives is a list of its own, not this one)
                }
                op => {
                    if op.operands().iter().any(|v| is(tracked, v)) || op.regions().iter().any(|g| tracked.iter().any(|v| g.mentions(*v))) {
                        return false;
                    }
                }
            }
        }
        true
    }

    /// The version of `key` handed parameter `n`'s list in registers: its
    /// parameters, then the list's length and room.
    pub(crate) fn request_regs(&mut self, key: &Key, kind: Kind, n: usize) -> R<FunctionValue<'ctx>> {
        if let Some(f) = self.regs_fns.get(&(key.clone(), kind)) {
            return Ok(*f);
        }
        let s = self.spec(key)?;
        let base = self.fn_type(&s.params, s.ret);
        let i64t = self.ctx.i64_type();
        let mut ps: Vec<BasicMetadataTypeEnum> = base.get_param_types();
        ps.push(i64t.into());
        ps.push(i64t.into());
        let ty = match base.get_return_type() {
            Some(r) => r.fn_type(&ps, false),
            None => self.ctx.void_type().fn_type(&ps, false),
        };
        let name = format!("{}${}.regs{n}", self.p.fns[key.0].symbol, ty_suffix(&key.1));
        let f = self.module.add_function(&name, ty, Some(Linkage::Internal));
        self.regs_fns.insert((key.clone(), kind), f);
        self.regs_queue.push((key.clone(), kind, n));
        Ok(f)
    }

    /// Parameter `n` taken: its list held once and of i64, its length and
    /// room in registers (handed in, in the `.regs` version). A countdown's
    /// whole result reserved once that list is the function's own: a shared
    /// list (an immortal `[]`) is copied first, and in the `.regs` version
    /// the header's length is stale, so nothing is reserved there.
    pub(crate) fn regs_take(&mut self, dst: Val, n: usize, p: PointerValue<'ctx>) -> R<V<'ctx>> {
        let (p, len, room) = match self.regs_in {
            Some((len, room)) => (p, len, room),
            None => {
                let f = self.module.get_function("mim_own_i64").unwrap_or_else(|| self.module.add_function("mim_own_i64", self.ptr.fn_type(&[self.ptr.into()], false), Some(Linkage::External)));
                let q = self.b.build_call(f, &[p.into()], "").s()?.try_as_basic_value().basic().unwrap().into_pointer_value();
                let q = self.countdown_reserve(n, q)?;
                let (len, room) = self.reg_header(q)?;
                (q, len, room)
            }
        };
        self.reg_lists.insert(dst.0, (p, len, room));
        self.regs_vals.insert(dst.0);
        Ok(V::P(p, true))
    }

    /// `if c { …; f(…, push(xs, a)) } else { …; f(…, push(xs, b)) }` in a
    /// function keeping `xs` in registers, both branches pushing onto it and
    /// calling the function last, the rest of each branch numbers worked
    /// out (and elements read that were read before the `if`): one push of
    /// `c ? a : b` and one call, its differing numbers chosen the same way.
    /// Merge sort's step: the branch on which list's element is the smaller
    /// was guessed wrong half the time on random numbers (C's loop is
    /// branch-free); chosen, there is nothing to guess.
    pub(crate) fn regs_fold_ok(&self, r: &Region, at: &mimic_ir::Inst, then: &Region, els: &Region) -> bool {
        let Some(n) = self.regs_param else { return false };
        let before: Vec<&mimic_ir::Inst> = r.insts.iter().take_while(|i| !std::ptr::eq(*i, at)).collect();
        let num = |t: &mimic_ir::Ty| matches!(t, mimic_ir::Ty::I64 | mimic_ir::Ty::Bool);
        let shape = |b: &Region| -> Option<Val> {
            let k = b.insts.len();
            if k < 2 {
                return None;
            }
            let (push, call) = (&b.insts[k - 2], &b.insts[k - 1]);
            let Op::Push { list, value, moved: true } = push.op else { return None };
            let Op::Call { ctx: 0, ref args, ref views, .. } = call.op else { return None };
            if !views.is_empty() {
                return None;
            }
            if !self.regs_vals.contains(&list.0) || b.result != Some(call.dst) || args.get(n) != Some(&push.dst) {
                return None;
            }
            for i in &b.insts[..k - 2] {
                let ok = match &i.op {
                    Op::Int(_) | Op::Bool(_) => true,
                    Op::Bin(op, _, _) => {
                        use mimic_syntax::ast::BinOp::*;
                        num(&i.ty) && matches!(op, Add | Sub | Mul | Eq | Ne | Lt | Le | Gt | Ge | Max | Min | BitAnd | BitOr | BitXor)
                    }
                    // (an element read before the `if` too: in range)
                    Op::Index(l, x, _, _) => i.ty == mimic_ir::Ty::I64 && !self.regs_vals.contains(&l.0) && before.iter().any(|j| matches!(j.op, Op::Index(l2, x2, _, _) if l2 == *l && x2 == *x)),
                    _ => false,
                };
                if !ok {
                    return None;
                }
            }
            let _ = value;
            Some(list)
        };
        let (Some(l1), Some(l2)) = (shape(then), shape(els)) else { return false };
        let (Some(c1), Some(c2)) = (then.insts.last(), els.insts.last()) else { return false };
        let (Op::Call { site: s1, callee: f1, args: a1, moves: m1, .. }, Op::Call { site: s2, callee: f2, args: a2, moves: m2, .. }) = (&c1.op, &c2.op) else { return false };
        let key = self.cur_key.as_ref();
        let spec = self.cur_spec.as_ref();
        if l1 != l2 || f1 != f2 || m1 != m2 || a1.len() != a2.len() || spec.and_then(|s| s.calls.get(s1)) != key || spec.and_then(|s| s.calls.get(s2)) != key {
            return false;
        }
        let Some(k) = key else { return false };
        (0..a1.len()).all(|j| j == n || a1[j] == a2[j] || matches!(k.1.get(j), Some(Ty::I64 | Ty::Bool)))
    }

    /// The `if` [`Cg::regs_fold_ok`] accepts, compiled so.
    pub(crate) fn regs_fold(&mut self, f: &Function, cond: V<'ctx>, then: &Region, els: &Region, vals: &mut Vec<Option<V<'ctx>>>) -> R<V<'ctx>> {
        let n = self.regs_param.ok_or("internal compiler error: no list in registers")?;
        let c = self.truth(cond)?;
        let (kt, ke) = (then.insts.len(), els.insts.len());
        for i in &then.insts[..kt - 2] {
            self.ir_one(f, then, i, vals)?;
        }
        for i in &els.insts[..ke - 2] {
            self.ir_one(f, els, i, vals)?;
        }
        let get = |vals: &Vec<Option<V<'ctx>>>, v: Val| vals[v.0 as usize].ok_or_else(|| format!("internal compiler error: IR value {v} has no LLVM value"));
        let (push, call) = (&then.insts[kt - 2], &then.insts[kt - 1]);
        let (epush, ecall) = (&els.insts[ke - 2], &els.insts[ke - 1]);
        let (Op::Push { list, value: tv, .. }, Op::Push { value: ev, .. }) = (&push.op, &epush.op) else { return Err("internal compiler error: a folded `if` without its push".into()) };
        let (Op::Call { site, callee, args: ta, takes, moves, .. }, Op::Call { args: ea, .. }) = (&call.op, &ecall.op) else { return Err("internal compiler error: a folded `if` without its call".into()) };
        // a value chosen by the condition: a new IR value of its own
        let choose = |cg: &mut Self, vals: &mut Vec<Option<V<'ctx>>>, a: Val, b: Val| -> R<Val> {
            let (x, y) = (get(vals, a)?, get(vals, b)?);
            let v = match (x, y) {
                (V::B(x), V::B(y)) => V::B(cg.b.build_select(c, x, y, "").s()?.into_int_value()),
                _ => V::I(cg.b.build_select(c, cg.to_i64(x)?, cg.to_i64(y)?, "").s()?.into_int_value()),
            };
            vals.push(Some(v));
            Ok(Val(vals.len() as u32 - 1))
        };
        let x = choose(self, vals, *tv, *ev)?;
        let p = mimic_ir::Inst { dst: push.dst, ty: push.ty, op: Op::Push { list: *list, value: x, moved: true }, span: push.span };
        self.ir_one(f, then, &p, vals)?;
        let mut args = Vec::with_capacity(ta.len());
        for j in 0..ta.len() {
            args.push(if j == n || ta[j] == ea[j] { ta[j] } else { choose(self, vals, ta[j], ea[j])? });
        }
        let c2 = mimic_ir::Inst { dst: call.dst, ty: call.ty, op: Op::Call { site: *site, callee: *callee, args, takes: takes.clone(), moves: moves.clone(), ctx: 0, views: Vec::new() }, span: call.span };
        self.ir_one(f, then, &c2, vals)?;
        get(vals, call.dst)
    }
}

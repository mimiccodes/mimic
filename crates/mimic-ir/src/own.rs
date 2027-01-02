//! Ownership (docs/design/ownership.md): each value on the heap a region
//! owns (a call's, a map's, an `if`'s, a record made or changed, a
//! parameter the function takes over, …) ends at its last use there. That
//! use takes it when it can: a call whose callee takes the argument over,
//! the base of `{ r with … }` (changed in place, then, when nothing else
//! holds it). Otherwise it is released right after, by an explicit
//! [`Op::Drop`], not at the end of the region: freed as soon as nothing
//! reads it, the next value made can take its memory.
//!
//! A field read from an owned record borrows it (no reference of its own)
//! when its uses are all here, outside any inner region, and it is not
//! what the region yields: the record then lives until the field's last
//! use, and is not handed over where the field is read.
//!
//! A last use inside a loop's regions is no last use there (the step runs
//! again): the value is released after the loop. A value whose last use is
//! inside an `if`'s branches is handed down to both: each branch ends it in
//! its own way (taken, released, yielded), or releases it first thing when
//! it does not read it. The region's result is never released: it moves out.

use crate::{Function, Inst, Op, Piece, Region, Ty, Val, owns};

/// Places the drops and moves of the whole function.
pub fn function(f: &mut Function) {
    SELF.with(|n| *n.borrow_mut() = f.name.rsplit("::").next().unwrap_or("").to_string());
    LOOPS.with(|n| n.set(0));
    field_takes(&mut f.body);
    let mut next = f.values;
    // a parameter lent to the function lives through the whole call: its
    // fields and elements are borrowed anywhere in it (`grid[r][c]` of a
    // `[[i64]]` parameter took and dropped a reference to the row each read)
    let lent: Vec<Val> = f.body.insts.iter().filter(|i| matches!(i.op, Op::Param(_)) && matches!(i.ty, Ty::List(_) | Ty::Rec(_))).map(|i| i.dst).collect();
    region(&mut f.body, &mut next, &[], &lent);
    f.values = next;
}

/// `given`: values an enclosing `if` handed down (owned by this region);
/// `outer`: values owned by enclosing regions that outlive this one (their
/// fields may be borrowed here too).
fn region(r: &mut Region, next: &mut u32, given: &[Val], outer: &[Val]) {
    // fields borrowed from the owned values (each with its record)
    let mut roots: Vec<Val> = given.to_vec();
    roots.extend(r.insts.iter().filter(|i| owns(i)).map(|i| i.dst));
    roots.extend_from_slice(outer);
    let in_regions = |r: &Region, v: Val| r.insts.iter().any(|i| i.op.any_region(&mut |g| g.mentions(v)));
    let mut alias: Vec<(Val, Val)> = Vec::new();
    // (an element of a list of records or rows too: `words[t.w]` read each
    // step of a loop took a reference of its own and dropped it)
    let fields: Vec<(usize, Val, Val)> = r.insts.iter().enumerate().filter_map(|(k, i)| match i.op {
        Op::Field { base, .. } | Op::Index(base, ..) => Some((k, i.dst, base)),
        _ => None,
    }).collect();
    for (k, dst, base) in fields {
        let root = alias.iter().find(|a| a.0 == base).map_or(base, |a| a.1);
        let taken = matches!(r.insts[k].op, Op::Field { take: true, .. });
        // (read in an inner region too when the record is an enclosing
        // region's, which outlives this one: `f.fail` read in a loop's
        // step, in both branches of its `if`, after the step was inlined,
        // took a reference of its own every step)
        let lives_on = outer.contains(&root);
        if !taken && matches!(r.insts[k].ty, Ty::List(_) | Ty::Rec(_)) && roots.contains(&root) && r.result != Some(dst) && (lives_on || !in_regions(r, dst)) {
            match &mut r.insts[k].op {
                Op::Field { borrow, .. } | Op::Index(_, _, _, borrow) => *borrow = true,
                _ => {}
            }
            alias.push((dst, root));
        }
    }
    // the owned values, with where each starts: handed down, then made here
    let mut owned: Vec<(usize, Val)> = given.iter().map(|v| (0, *v)).collect();
    owned.extend(r.insts.iter().enumerate().filter(|(_, i)| owns(i)).map(|(k, i)| (k + 1, i.dst)));
    // (where a drop goes, before which instruction; values handed down to an `if`)
    let mut drops: Vec<(usize, Val)> = Vec::new();
    let mut down: Vec<(usize, Val)> = Vec::new();
    // (the last instruction reading each value, itself or in its regions;
    // and itself: one walk of the region, not one per owned value)
    let mut reads = LAST.take();
    if owned.iter().any(|&(_, v)| r.result != Some(v)) {
        reads.fill(r);
    }
    for (from, v) in owned {
        if r.result == Some(v) {
            continue;
        }
        // (its fields borrowed: their uses are its uses)
        let mine: Vec<Val> = alias.iter().filter(|a| a.1 == v).map(|a| a.0).collect();
        let last = std::iter::once(reads.deep(v)).chain(mine.iter().map(|a| reads.own(*a))).flatten().filter(|&j| j >= from).max();
        // (checked against a walk with MIMIC_IR_VERIFY=1, the golden tests:
        // a difference stops the build; not in every debug build of the
        // compiler, which the walk would slow)
        if crate::verify_each().1 {
            let walked = (from..r.insts.len()).rev().find(|&j| {
                let op = &r.insts[j].op;
                op.mentions(v) || mine.iter().any(|a| op.reads(*a))
            });
            assert_eq!(last, walked, "internal compiler error: own: the last use of {v} found two ways");
        }
        let Some(j) = last else {
            drops.push((from, v));
            continue;
        };
        let reads_field = r.insts[j].op.any_operand(&mut |o| mine.contains(&o));
        if !reads_field && take(&mut r.insts[j].op, v) {
            continue;
        }
        if let Op::If { cond, .. } = &r.insts[j].op
            && *cond != v
        {
            down.push((j, v));
            continue;
        }
        drops.push((j + 1, v));
    }
    reads.clear();
    LAST.set(reads);
    for (j, inst) in r.insts.iter_mut().enumerate() {
        match &mut inst.op {
            // (what lives on past the instruction: all but what it is handed)
            Op::If { then, els, .. } => {
                let mine: Vec<Val> = down.iter().filter(|d| d.0 == j).map(|d| d.1).collect();
                let live: Vec<Val> = roots.iter().copied().filter(|v| !mine.contains(v)).collect();
                region(then, next, &mine, &live);
                region(els, next, &mine, &live);
                // a branch giving a list or record held outside it, not
                // handed down to it (still used after the `if`): a reference
                // of the `if`'s own, else both would release the one
                // (`authority` = `after` in `parse::url`, then `after` read)
                if matches!(inst.ty, Ty::List(_) | Ty::Rec(_)) {
                    for g in [then, els] {
                        if let Some(v) = g.result
                            && !mine.contains(&v)
                            && !g.insts.iter().any(|i| i.dst == v)
                        {
                            let dst = Val(*next);
                            *next += 1;
                            let span = g.insts.last().map(|i| i.span).unwrap_or(inst.span);
                            g.insts.push(Inst { dst, ty: inst.ty, op: Op::Share(v), span });
                            g.result = Some(dst);
                        }
                    }
                }
            }
            // a state on the heap: given to the step (which takes it on or
            // releases it), lent to `done`
            Op::Loop { done, step, var, .. } => {
                let heap = matches!(inst.ty, Ty::List(_) | Ty::Rec(_));
                if let Some(d) = done {
                    let mut lent = roots.clone();
                    if heap {
                        lent.push(*var);
                    }
                    LOOPS.with(|n| n.set(n.get() + 1));
                    region(d, next, &[], &lent);
                    LOOPS.with(|n| n.set(n.get() - 1));
                }
                let given: &[Val] = if heap { std::slice::from_ref(var) } else { &[] };
                LOOPS.with(|n| n.set(n.get() + 1));
                region(step, next, given, &roots);
                LOOPS.with(|n| n.set(n.get() - 1));
            }
            _ => {}
        }
    }
    // inserted from the last place back, so earlier places stay right
    drops.sort_by_key(|&(j, v)| std::cmp::Reverse((j, v)));
    for (j, v) in drops {
        let span = r.insts.get(j.saturating_sub(1)).map(|i| i.span).unwrap_or_default();
        let dst = Val(*next);
        *next += 1;
        r.insts.insert(j, Inst { dst, ty: Ty::Unit, op: Op::Drop(v), span });
    }
}

thread_local! {
    /// [`LastReads`]' tables, kept from one region to the next.
    static LAST: std::cell::Cell<LastReads> = std::cell::Cell::new(LastReads::default());
}

/// For each value a region's instructions read, the last instruction that
/// reads it itself or in its regions (`deep`), and the last that reads it
/// itself (`own`): one walk of the region, where a backward scan for each
/// owned value walked it again each time. Indexed by value (the
/// instruction's place plus one; 0: none), the entries set listed in
/// `touched` to be cleared after.
#[derive(Default)]
struct LastReads {
    deep: Vec<u32>,
    own: Vec<u32>,
    touched: Vec<Val>,
}

impl LastReads {
    fn fill(&mut self, r: &Region) {
        for (j, i) in r.insts.iter().enumerate() {
            i.op.each_operand(&mut |v| self.set(v, j, true));
            i.op.any_region(&mut |g| {
                self.inner(g, j);
                false
            });
        }
    }

    fn inner(&mut self, g: &Region, j: usize) {
        if let Some(v) = g.result {
            self.set(v, j, false);
        }
        for i in &g.insts {
            i.op.each_operand(&mut |v| self.set(v, j, false));
            i.op.any_region(&mut |h| {
                self.inner(h, j);
                false
            });
        }
    }

    fn set(&mut self, v: Val, j: usize, own: bool) {
        let k = v.0 as usize;
        if k >= self.deep.len() {
            self.deep.resize(k + 1, 0);
            self.own.resize(k + 1, 0);
        }
        if self.deep[k] == 0 && self.own[k] == 0 {
            self.touched.push(v);
        }
        self.deep[k] = j as u32 + 1;
        if own {
            self.own[k] = j as u32 + 1;
        }
    }

    fn deep(&self, v: Val) -> Option<usize> {
        self.deep.get(v.0 as usize).filter(|&&j| j > 0).map(|&j| j as usize - 1)
    }

    fn own(&self, v: Val) -> Option<usize> {
        self.own.get(v.0 as usize).filter(|&&j| j > 0).map(|&j| j as usize - 1)
    }

    fn clear(&mut self) {
        for v in self.touched.drain(..) {
            self.deep[v.0 as usize] = 0;
            self.own[v.0 as usize] = 0;
        }
    }
}

/// Where a value is used: the path of (instruction, region) from the
/// function's body down to the instruction that reads it (its region
/// `usize::MAX`: the instruction itself; an index past the last
/// instruction: the region's result), each level marked when it is a loop.
type Place = Vec<(usize, usize, bool)>;

/// What a use of a record does with it.
#[derive(Clone, PartialEq)]
enum Use {
    /// reads field `k`
    Field(u32),
    /// is the base of a `with` writing these fields with new values (not
    /// changing them from the old ones)
    With(Vec<u32>, Vec<u32>),
    /// anything else (handed to a call, yielded, embedded, …)
    Whole,
}

/// Marks the field reads that can take their field out of the record
/// ([`Op::Field`]'s `take`): a list or record field of a record the function
/// owns, read once on its path, where everything that can run after the read
/// only reads other fields of the record or is a `with` on it writing that
/// field anew, and the list read is written back by that `with` or changed
/// by a put, push or concat. (`let o = if c { push(s.out, x) } else { s.out }` then
/// `{ s with out: o }`: the list goes through a `let` and an `if` on its way
/// back into the record, and changes in place there instead of being copied
/// on every step.) Reads inside a loop of the record's region stay as they are
/// (the loop runs them again).
fn field_takes(body: &mut Region) {
    fn scan(r: &Region, at: &mut Place, owned: &mut Vec<(Val, Place)>, uses: &mut Vec<(Val, Place, Use, Val)>) {
        for (j, i) in r.insts.iter().enumerate() {
            let mut here = at.clone();
            here.push((j, usize::MAX, false));
            if owns(i) && matches!(i.ty, Ty::Rec(_)) {
                owned.push((i.dst, at.clone()));
            }
            let ops = i.op.operands();
            for v in ops.iter().copied().collect::<std::collections::BTreeSet<_>>() {
                let u = match &i.op {
                    Op::Field { base, k, .. } if *base == v => Use::Field(*k),
                    Op::With { base, fields, changes, .. } if *base == v && ops.iter().filter(|o| **o == v).count() == 1 => {
                        Use::With(fields.iter().map(|f| f.0).collect(), changes.iter().map(|c| c.0).collect())
                    }
                    _ => Use::Whole,
                };
                uses.push((v, here.clone(), u, i.dst));
            }
            let is_loop = matches!(i.op, Op::Loop { .. });
            // a loop's record state: owned by its step (the step takes it on
            // and yields the next), as a parameter taken over is by a
            // function (a step inlined in place reads its fields from it)
            if let Op::Loop { var, done, .. } = &i.op
                && matches!(i.ty, Ty::Rec(_))
            {
                let mut home = at.clone();
                home.push((j, done.is_some() as usize, true));
                owned.push((*var, home));
            }
            for (g, reg) in i.op.regions().into_iter().enumerate() {
                at.push((j, g, is_loop));
                scan(reg, at, owned, uses);
                at.pop();
            }
        }
        if let Some(v) = r.result {
            let mut here = at.clone();
            here.push((r.insts.len(), usize::MAX, false));
            uses.push((v, here, Use::Whole, Val(u32::MAX)));
        }
    }
    let (mut owned, mut uses) = (Vec::new(), Vec::new());
    scan(body, &mut Vec::new(), &mut owned, &mut uses);
    // the lists a put, push or concat changes (and the whole lists of a
    // join, made in the block of one handed over to it: Piece::Own)
    fn changed_lists(r: &Region, out: &mut Vec<Val>) {
        for i in &r.insts {
            if let Op::Put { list, .. } | Op::Push { list, .. } | Op::Concat { list, .. } = &i.op {
                out.push(*list);
            }
            if let Op::Join(ps) = &i.op {
                out.extend(ps.iter().filter_map(|p| match p {
                    Piece::Whole(v) => Some(*v),
                    _ => None,
                }));
            }
            for g in i.op.regions() {
                changed_lists(g, out);
            }
        }
    }
    let mut changed = Vec::new();
    changed_lists(body, &mut changed);
    // how a use `b` stands to the read `a`: in another branch of an `if`
    // (None), or before (Some(false)) or after (Some(true)) it
    let order = |a: &Place, b: &Place| -> Option<bool> {
        let d = a.iter().zip(b).take_while(|(x, y)| x == y).count();
        let (x, y) = (a[d], b[d]);
        if x.0 == y.0 {
            // the same instruction: two of its regions (an `if`'s branches;
            // a loop's run again and again: after), or the instruction
            // itself and a region of it (an `if`'s condition runs first)
            if x.1 != usize::MAX && y.1 != usize::MAX {
                return if x.2 { Some(true) } else { None };
            }
            return Some(y.1 != usize::MAX);
        }
        Some(y.0 > x.0)
    };
    let mut takes = Vec::new();
    for (f, at, u, dst) in &uses {
        let Use::Field(k) = u else { continue };
        let Some((_, home)) = owned.iter().find(|(v, _)| v == f) else { continue };
        // (not inside a loop of the record's region)
        if !at.starts_with(home) || at[home.len()..].iter().any(|l| l.2) {
            continue;
        }
        // (a loop's state: only its uses in the step; `done` sees the
        // next state, the step's record put back together)
        let others = || uses.iter().filter(|(v, p, _, d)| v == f && !(p == at && d == dst) && p.starts_with(home));
        // only worth it when the record is rebuilt with this field replaced:
        // a plain read keeps its borrow, with no rc check
        let rebuilt = others().any(|(_, p, w, _)| order(at, p) == Some(true) && matches!(w, Use::With(writes, _) if writes.contains(k)));
        // or the list read is then changed (a loop's result taken apart:
        // `(concat(end.out, trailer), end.ops)`), in place once taken
        let ok = (rebuilt || changed.contains(dst)) && others().all(|(_, p, w, _)| match (order(at, p), w) {
            (None, _) => true,
            (_, Use::Field(j)) => j != k,
            (Some(false), _) => true,
            (Some(true), Use::With(writes, changes)) => writes.contains(k) && !changes.contains(k),
            (Some(true), _) => false,
        });
        if ok {
            takes.push(*dst);
        }
    }
    fn mark(r: &mut Region, takes: &[Val]) {
        for i in &mut r.insts {
            if takes.contains(&i.dst)
                && matches!(i.ty, Ty::List(_) | Ty::Rec(_))
                && let Op::Field { take, .. } = &mut i.op
            {
                *take = true;
            }
            match &mut i.op {
                Op::If { then, els, .. } => {
                    mark(then, takes);
                    mark(els, takes);
                }
                Op::Loop { done, step, .. } => {
                    if let Some(d) = done {
                        mark(d, takes);
                    }
                    mark(step, takes);
                }
                _ => {}
            }
        }
    }
    mark(body, &takes);
}

thread_local! {
    /// The name of the function being placed (its last segment)
    static SELF: std::cell::RefCell<String> = const { std::cell::RefCell::new(String::new()) };
    /// How many loops the region being placed is inside
    static LOOPS: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

/// Whether the embedded expression `e` ends with a call to the function
/// itself (in every branch that ends with a call): text handed to it moves,
/// so that nothing is left to release after the call, and the recursion
/// runs as a loop (`make_rows(n - 1, d, push(acc, row))`)
fn ends_in_self_call(e: &mimic_syntax::ast::Expr) -> bool {
    use mimic_syntax::ast::ExprKind;
    let me = SELF.with(|n| n.borrow().clone());
    fn ends(e: &mimic_syntax::ast::Expr, me: &str) -> bool {
        match &e.kind {
            ExprKind::Call { callee, .. } => matches!(&callee.kind, ExprKind::Path(p) if p.last().is_some_and(|l| l == me)),
            ExprKind::Block(b) | ExprKind::Unsafe(b) => b.tail.as_deref().is_some_and(|t| ends(t, me)),
            ExprKind::If { then, els, .. } => then.tail.as_deref().is_some_and(|t| ends(t, me)) || els.as_deref().is_some_and(|x| ends(x, me)),
            _ => false,
        }
    }
    !me.is_empty() && ends(e, &me)
}

/// Whether `e` is `name + …` (`name + a + b` too): text appended to `name`.
fn appends_to(e: &mimic_syntax::ast::Expr, name: &str) -> bool {
    use mimic_syntax::ast::{BinOp, ExprKind};
    match &e.kind {
        ExprKind::Binary { op: BinOp::Add, lhs, .. } => matches!(&lhs.kind, ExprKind::Path(p) if p.len() == 1 && p[0] == name) || appends_to(lhs, name),
        _ => false,
    }
}

/// Whether `op`, the last use of the owned `v`, takes it (and marks it so):
/// a call's argument its callee takes over, the base of a `with`; read
/// there once, not inside a region.
fn take(op: &mut Op, v: Val) -> bool {
    if op.any_region(&mut |g| g.mentions(v)) {
        return false;
    }
    // (read there once)
    let mut n = 0;
    op.each_operand(&mut |o| n += (o == v) as usize);
    if n != 1 {
        return false;
    }
    match op {
        Op::Call { args, takes, moves, .. } => match args.iter().position(|a| *a == v) {
            Some(k) if takes[k] => {
                moves[k] = true;
                true
            }
            _ => false,
        },
        Op::With { base, moved, .. } | Op::Put { list: base, moved, .. } | Op::Push { list: base, moved, .. } | Op::Concat { list: base, moved, .. } | Op::MapCell { map: base, moved, .. } if *base == v => {
            *moved = true;
            true
        }
        // a whole list of a join: handed over, the join made in its block
        // where it can be (Piece::Own; not beside a view's bytes, which only
        // the join of bytes made in the code reads). Not in a loop: a join
        // made at each step is short, and the code's own join of bytes
        // (no runtime call) is quicker there
        Op::Join(ps) if LOOPS.with(|n| n.get()) == 0 && !ps.iter().any(|p| matches!(p, Piece::Part(..))) => match ps.iter().position(|p| matches!(p, Piece::Whole(w) if *w == v)) {
            Some(k) => {
                ps[k] = Piece::Own(v);
                true
            }
            None => false,
        },
        Op::Put { .. } | Op::Push { .. } | Op::Concat { .. } | Op::Join(_) | Op::MapCell { .. } => false,
        Op::With { fields, moves, .. } => match fields.iter().position(|f| f.1 == v) {
            Some(k) => {
                moves[k] = true;
                true
            }
            // (a number a change reads)
            None => false,
        },
        // a loop's first state: the loop holds it on
        Op::Loop { init, moved, .. } if *init == v => {
            *moved = true;
            true
        }
        Op::Record { fields, moves, .. } | Op::Pack { parts: fields, moves } => {
            let k = fields.iter().position(|f| *f == v).expect("an operand");
            moves[k] = true;
            true
        }
        // a record an embedded expression reads last: the old path moves it
        // on where it can (`start ▷ evolve(…)` changes it in place), else
        // releases it after the expression
        // (a list too, of any element type but text: `push(acc, x)` at the
        // list's last use grows it in place. Text stays lent: moving it into
        // the old path made `roman`, `semver` and `url` slower)
        // (text too into one that ends with the function calling itself)
        // (not a variable a lazy `let` substituted into the expression reads
        // too: moved at its own use, its slot was empty when the lazy one,
        // `≢ b` in `b * weights`, came to read it)
        Op::Embed { uses, moves, expr, lazies, .. } => match uses.iter().position(|u| u.1 == v) {
            Some(k) if lazies_read(lazies, &uses[k].0) => false,
            Some(k)
                if matches!(uses[k].2, Ty::Rec(_))
                    || matches!(uses[k].2, Ty::List(t) if !matches!(t, mimic_check::types::Ty::Arr(mimic_check::types::El::Char, _)))
                    // SAFETY: the expression is a node of the Program, which outlives its IR
                    || (matches!(uses[k].2, Ty::List(_)) && ends_in_self_call(unsafe { &**expr }))
                    // (text into `acc + part`, `acc` leftmost: appended in
                    // place where nothing else holds it, where each step of
                    // a recursion copied the whole text)
                    // SAFETY: as above
                    || (matches!(uses[k].2, Ty::List(_)) && appends_to(unsafe { &**expr }, &uses[k].0)) =>
            {
                moves[k] = true;
                true
            }
            _ => false,
        },
        _ => false,
    }
}

/// Whether one of an embedding's lazy `let`s reads `name`.
fn lazies_read(lazies: &[(String, *const mimic_syntax::ast::Expr)], name: &str) -> bool {
    lazies.iter().any(|(_, e)| {
        let mut hit = false;
        // SAFETY: the expressions are nodes of the Program, which outlives its IR
        unsafe { &**e }.walk(&mut |x| {
            if matches!(&x.kind, mimic_syntax::ast::ExprKind::Path(p) if p.len() == 1 && p[0] == name) {
                hit = true;
            }
        });
        hit
    })
}

#[cfg(test)]
mod tests {
    use crate::{Function, Inst, Op, Region, Tree, Ty, Val};
    use mimic_check::types::{El, Ty as C};
    use mimic_syntax::glyphs::Prim;

    fn inst(dst: u32, ty: Ty, op: Op) -> Inst {
        Inst { dst: Val(dst), ty, op, span: Default::default() }
    }

    fn list() -> Ty {
        Ty::List(C::Arr(El::I64, 0))
    }

    fn drops(r: &Region) -> Vec<(usize, Val)> {
        r.insts.iter().enumerate().filter_map(|(k, i)| if let Op::Drop(v) = i.op { Some((k, v)) } else { None }).collect()
    }

    #[test]
    fn released_after_its_last_use_not_at_the_end() {
        // %1 = map ⍳%0; %2 = reduce Sum %1[i]; %3 = %0 * %0 (no list); result %3
        let mut f = Function {
            name: "t".into(),
            params: vec![("n".into(), Ty::I64)],
            ret: Ty::I64,
            body: Region {
                insts: vec![
                    inst(0, Ty::I64, Op::Param(0)),
                    inst(1, list(), Op::Map(Tree::Iota(Val(0)))),
                    inst(2, Ty::I64, Op::Reduce(Prim::Sum, Tree::Leaf(Val(1), El::I64), El::I64)),
                    inst(3, Ty::I64, Op::Bin(mimic_syntax::ast::BinOp::Mul, Val(0), Val(0))),
                ],
                result: Some(Val(3)),
            },
            values: 4,
            inlined: Vec::new(),
            stack: Vec::new(), ret_block: None,
        };
        super::function(&mut f);
        assert_eq!(drops(&f.body), vec![(3, Val(1))]);
        assert_eq!(f.values, 5);
    }

    #[test]
    fn a_result_moves_out_and_a_loop_holds_its_list() {
        // %1 = map ⍳%0; loop %3 = %0 { step: reduce Sum %1[i] }; result %1
        let step = Region { insts: vec![inst(4, Ty::I64, Op::Reduce(Prim::Sum, Tree::Leaf(Val(1), El::I64), El::I64))], result: Some(Val(4)) };
        let mut body = Region {
            insts: vec![
                inst(0, Ty::I64, Op::Param(0)),
                inst(1, list(), Op::Map(Tree::Iota(Val(0)))),
                inst(2, Ty::I64, Op::Loop { init: Val(0), var: Val(3), count: Some(Val(0)), index: None, done: None, step, moved: false, extra: Vec::new() }),
            ],
            result: Some(Val(1)),
        };
        let mut next = 5;
        super::region(&mut body, &mut next, &[], &[]);
        assert!(drops(&body).is_empty(), "the result is not released");
        // the same list not yielded: released after the loop, not in it
        body.result = Some(Val(2));
        super::region(&mut body, &mut next, &[], &[]);
        assert_eq!(drops(&body), vec![(3, Val(1))]);
        let Op::Loop { step, .. } = &body.insts[2].op else { panic!() };
        assert!(drops(step).is_empty());
    }

    fn call(dst: u32, ty: Ty, args: Vec<Val>, takes: Vec<bool>) -> Inst {
        let moves = vec![false; args.len()];
        inst(dst, ty, Op::Call { site: 0, callee: 0, args, takes, moves, ctx: 0, views: Vec::new() })
    }

    #[test]
    fn a_callee_that_takes_its_argument_gets_it_at_the_last_use() {
        // %1 = map ⍳%0; %2 = call f(%1) (f takes it); %3 = call g(%1) (takes it); result %3
        let mut body = Region {
            insts: vec![inst(0, Ty::I64, Op::Param(0)), inst(1, list(), Op::Map(Tree::Iota(Val(0)))), call(2, Ty::I64, vec![Val(1)], vec![true]), call(3, list(), vec![Val(1)], vec![true])],
            result: Some(Val(3)),
        };
        let mut next = 4;
        super::region(&mut body, &mut next, &[], &[]);
        let moved = |k: usize| if let Op::Call { moves, .. } = &body.insts[k].op { moves[0] } else { panic!() };
        // the first is not the last use (lent); the second takes it, so no drop
        assert!(!moved(2) && moved(3));
        assert!(drops(&body).is_empty());
    }

    #[test]
    fn an_if_hands_its_branches_the_value_they_end() {
        // %1 = map ⍳%0; %4 = if %0 { %2 = call f(%1) (takes it); yield %2 } else { %3 = 1; yield %3 }
        let then = Region { insts: vec![call(2, Ty::I64, vec![Val(1)], vec![true])], result: Some(Val(2)) };
        let els = Region { insts: vec![inst(3, Ty::I64, Op::Int(1))], result: Some(Val(3)) };
        let mut body = Region {
            insts: vec![inst(0, Ty::Bool, Op::Param(0)), inst(1, list(), Op::Map(Tree::Iota(Val(0)))), inst(4, Ty::I64, Op::If { cond: Val(0), then, els })],
            result: Some(Val(4)),
        };
        let mut next = 5;
        super::region(&mut body, &mut next, &[], &[]);
        assert!(drops(&body).is_empty(), "not released after the if");
        let Op::If { then, els, .. } = &body.insts[2].op else { panic!() };
        assert!(matches!(&then.insts[0].op, Op::Call { moves, .. } if moves[0]), "taken in one branch");
        assert_eq!(drops(els), vec![(0, Val(1))], "released first thing in the other");
    }

    #[test]
    fn a_field_borrows_its_record_which_lives_until_the_field_is_done() {
        // %1 = take; %2 = %1.field 0 (a list); %3 = len %2; %4 = call f(%1) (takes it); %5 = len %2; result %5
        let rec = Ty::Rec(C::Obj(0));
        let mut body = Region {
            insts: vec![
                inst(1, rec, Op::Take(0)),
                inst(2, list(), Op::Field { base: Val(1), tid: 0, var: None, k: 0, borrow: false, take: false }),
                inst(3, Ty::I64, Op::Len(Val(2))),
                call(4, Ty::I64, vec![Val(1)], vec![true]),
                inst(5, Ty::I64, Op::Len(Val(2))),
            ],
            result: Some(Val(5)),
        };
        let mut next = 6;
        super::region(&mut body, &mut next, &[], &[]);
        assert!(matches!(body.insts[1].op, Op::Field { borrow: true, .. }));
        // the call comes before the field's last use: lent, and the record
        // released after that use
        assert!(matches!(&body.insts[3].op, Op::Call { moves, .. } if !moves[0]));
        assert_eq!(drops(&body), vec![(5, Val(1))]);
    }
}


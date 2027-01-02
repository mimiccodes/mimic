//! Reuse: a number computed again from the same values is not computed
//! again. Named helpers that each take the state whole read the same
//! things over: each of a search's four neighbour looks reads the cell at
//! the queue's head (`s.queue[s.head]`) and splits it into a column and a
//! row (`c % w()`, `c div w()`), and a look that found a new cell has
//! pushed it onto that same queue before the next look reads the head
//! again. Lists and records are values: a `push` (or `concat`) leaves the
//! elements a list had as they were, and a `with` leaves the fields it does
//! not name, so the head read the first time is the head read every time.
//!
//! An instruction whose value an earlier one computes, where that one is
//! seen (before it in its region or a region around it), is dropped and its
//! uses read the earlier value: arithmetic, a call of a pure function, a
//! field holding a number (of a record, or of a union's variant), the
//! variant a union's value holds, and an element of a list of numbers, the list
//! the same or the same with elements added after it (the earlier read
//! went through, so the index is below the shorter length). A field read
//! through a `with` or an `if` whose branches all leave it alone is the
//! field of the record they start from. Reads of lists and records that
//! are left unused go too; nothing that may stop the program is dropped
//! unless an equal one ran before it.

use crate::{Change, Function, Op, Region, Ty, Val};
use std::collections::HashMap;

/// A value as the table knows it: a constant by what it is, anything else
/// by the value (after reuse).
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
enum N {
    V(u32),
    I(i64),
    F(u64),
    B(bool),
}

/// Where a list or a field comes from: field `k` of a record value, or a
/// value of its own.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
enum Root {
    Field(u32, u32),
    Val(u32),
}

/// What an instruction computes.
#[derive(Clone, PartialEq, Eq, Hash, Debug)]
enum Key {
    Bin(u8, N, N, Ty),
    Un(u8, N, Ty),
    Call(usize, Vec<N>, Ty),
    Field(Root, Ty),
    Index(Root, N, Ty),
    Tag(N),
    /// field `k` of a value of a union's variant: (value, variant, k)
    VField(u32, u32, u32, Ty),
}

/// Where a field's value comes from.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Src {
    /// a value the program has (set by a `with` or a record made)
    Known(Val),
    /// field `k` of this record value
    At(Val, u32),
}

/// What reuse reads of a value's definition: only the operations it looks
/// through, the parts it reads copied (a copy of every operation was kept,
/// an `if` with its regions whole).
#[derive(Clone, Default)]
enum Def {
    #[default]
    Other,
    Int(i64),
    Float(f64),
    Bool(bool),
    /// `{ base with fields }`, and for each field changed whether each of
    /// its changes only adds elements
    With { base: Val, fields: Vec<(u32, Val)>, changes: Vec<(u32, bool)> },
    /// a record made (not a union's variant)
    Record(Vec<Val>),
    /// an `if`: what each branch gives
    If(Option<Val>, Option<Val>),
    /// a `push` or `concat` onto this list
    Grown(Val),
    /// field `k` of a record (not a union's variant)
    Field(Val, u32),
}

impl Def {
    fn of(op: &Op) -> Def {
        match op {
            Op::Int(n) => Def::Int(*n),
            Op::Float(x) => Def::Float(*x),
            Op::Bool(b) => Def::Bool(*b),
            Op::With { base, fields, changes, .. } => Def::With {
                base: *base,
                fields: fields.clone(),
                changes: changes.iter().map(|(k, cs)| (*k, cs.iter().all(|c| matches!(c, Change::Push(_) | Change::Concat(_) | Change::Fill(..) | Change::Short(_))))).collect(),
            },
            Op::Record { var: None, fields, .. } => Def::Record(fields.clone()),
            Op::If { then, els, .. } => Def::If(then.result, els.result),
            Op::Push { list, .. } | Op::Concat { list, .. } => Def::Grown(*list),
            Op::Field { base, k, var: None, .. } => Def::Field(*base, *k),
            _ => Def::Other,
        }
    }
}

struct Cx<'a> {
    /// Each value's definition, by value.
    defs: Vec<Def>,
    subst: HashMap<Val, Val>,
    table: HashMap<Key, Val>,
    pure_fn: &'a mut dyn FnMut(mimic_check::FnId) -> bool,
    changed: bool,
}

/// Reuses what can be reused in the whole function (`pure_fn`: whether a
/// function of the program has no effects).
pub fn function(f: &mut Function, pure_fn: &mut dyn FnMut(mimic_check::FnId) -> bool) {
    let mut defs = vec![Def::Other; f.values as usize];
    collect(&f.body, &mut defs);
    let mut cx = Cx { defs, subst: HashMap::new(), table: HashMap::new(), pure_fn, changed: false };
    cx.region(&mut f.body);
    if !cx.changed {
        return;
    }
    // the reads of lists and records left unused (a field cannot fail)
    loop {
        let uses = crate::index::use_counts(&f.body, f.values);
        if !sweep(&mut f.body, &uses) {
            break;
        }
    }
}

fn collect(r: &Region, defs: &mut Vec<Def>) {
    for i in &r.insts {
        set(defs, i.dst, &i.op);
        i.op.any_region(&mut |g| {
            collect(g, defs);
            false
        });
    }
}

fn set(defs: &mut Vec<Def>, v: Val, op: &Op) {
    let k = v.0 as usize;
    if k >= defs.len() {
        defs.resize(k + 1, Def::Other);
    }
    defs[k] = Def::of(op);
}

/// Drops unused field reads and constants; whether it dropped any.
fn sweep(r: &mut Region, uses: &[u32]) -> bool {
    let before = r.insts.len();
    r.insts.retain(|i| !(matches!(i.op, Op::Field { .. } | Op::Int(_) | Op::Float(_) | Op::Bool(_)) && uses.get(i.dst.0 as usize).is_none_or(|n| *n == 0) && r.result != Some(i.dst)));
    let mut any = r.insts.len() != before;
    for i in &mut r.insts {
        match &mut i.op {
            Op::If { then, els, .. } => {
                any |= sweep(then, uses);
                any |= sweep(els, uses);
            }
            Op::Loop { done, step, .. } => {
                if let Some(d) = done {
                    any |= sweep(d, uses);
                }
                any |= sweep(step, uses);
            }
            _ => {}
        }
    }
    any
}

/// A number or truth value (what reuse gives again; a value on the heap
/// has references to count).
fn plain(t: Ty) -> bool {
    matches!(t, Ty::I64 | Ty::F64 | Ty::Bool | Ty::Int(_) | Ty::F32 | Ty::Cplx(_))
}

impl Cx<'_> {
    fn def(&self, v: Val) -> &Def {
        static OTHER: Def = Def::Other;
        self.defs.get(v.0 as usize).unwrap_or(&OTHER)
    }

    fn get(&self, v: Val) -> Val {
        self.subst.get(&v).copied().unwrap_or(v)
    }

    fn n(&self, v: Val) -> N {
        let v = self.get(v);
        match self.def(v) {
            Def::Int(n) => N::I(*n),
            Def::Float(x) => N::F(x.to_bits()),
            Def::Bool(b) => N::B(*b),
            _ => N::V(v.0),
        }
    }

    /// Where field `k` of record `r` comes from, and whether (a list) it
    /// has had elements added since.
    fn field(&self, r: Val, k: u32, depth: u32) -> (Src, bool) {
        let r = self.get(r);
        let here = (Src::At(r, k), false);
        if depth > 32 {
            return here;
        }
        match self.def(r) {
            Def::With { base, fields, changes } => {
                if let Some((_, v)) = fields.iter().find(|f| f.0 == k) {
                    return (Src::Known(self.get(*v)), false);
                }
                if let Some((_, appends)) = changes.iter().find(|c| c.0 == k) {
                    if !appends {
                        return here;
                    }
                    return (self.field(*base, k, depth + 1).0, true);
                }
                self.field(*base, k, depth + 1)
            }
            Def::Record(fields) => fields.get(k as usize).map_or(here, |v| (Src::Known(self.get(*v)), false)),
            Def::If(a, b) => {
                let (Some(a), Some(b)) = (*a, *b) else { return here };
                let (sa, ea) = self.field(a, k, depth + 1);
                let (sb, eb) = self.field(b, k, depth + 1);
                if sa == sb { (sa, ea || eb) } else { here }
            }
            _ => here,
        }
    }

    /// Where list `l` comes from, and whether elements were added to it
    /// since.
    fn list(&self, l: Val, depth: u32) -> (Root, bool) {
        let l = self.get(l);
        let here = (Root::Val(l.0), false);
        if depth > 32 {
            return here;
        }
        match self.def(l) {
            Def::Grown(list) => (self.list(*list, depth + 1).0, true),
            Def::Field(base, k) => match self.field(*base, *k, depth + 1) {
                (Src::Known(v), ext) => {
                    let (root, e2) = self.list(v, depth + 1);
                    (root, ext || e2)
                }
                (Src::At(r, k), ext) => (Root::Field(r.0, k), ext),
            },
            _ => here,
        }
    }

    fn region(&mut self, r: &mut Region) {
        let mut added: Vec<Key> = Vec::new();
        let mut j = 0;
        while j < r.insts.len() {
            rename(&mut r.insts[j].op, &self.subst);
            let (dst, ty) = (r.insts[j].dst, r.insts[j].ty);
            // the regions inside, each with what is seen here
            match &mut r.insts[j].op {
                Op::If { then, els, .. } => {
                    self.region(then);
                    self.region(els);
                }
                Op::Loop { done, step, .. } => {
                    if let Some(d) = done {
                        self.region(d);
                    }
                    self.region(step);
                }
                _ => {}
            }
            // (the op as renamed, for what reads it later; an `if`'s
            // results are renamed where they are read)
            if !r.insts[j].op.any_region(&mut |_| true) {
                set(&mut self.defs, dst, &r.insts[j].op);
            }
            let key = if plain(ty) { self.key(&r.insts[j].op, ty) } else { None };
            // a field holding a number set by a `with` or a record made
            // where it is seen: that value
            let known = match (&r.insts[j].op, plain(ty)) {
                (Op::Field { base, k, var: None, .. }, true) => match self.field(*base, *k, 0) {
                    (Src::Known(v), _) => Some(v),
                    _ => None,
                },
                _ => None,
            };
            let earlier = known.or_else(|| key.as_ref().and_then(|k| self.table.get(k).copied()));
            if let Some(e) = earlier
                && e != dst
            {
                self.subst.insert(dst, e);
                r.insts.remove(j);
                self.changed = true;
                continue;
            }
            if let Some(k) = key {
                // (an element read of a list with elements added: not what
                // a read of the list it started as may reuse)
                let grown = matches!(&r.insts[j].op, Op::Index(l, ..) if self.list(*l, 0).1);
                if !grown {
                    self.table.insert(k.clone(), dst);
                    added.push(k);
                }
            }
            j += 1;
        }
        if let Some(v) = r.result {
            r.result = Some(self.get(v));
        }
        for k in added {
            self.table.remove(&k);
        }
    }

    fn key(&mut self, op: &Op, ty: Ty) -> Option<Key> {
        Some(match op {
            Op::Bin(o, a, b) => Key::Bin(*o as u8, self.n(*a), self.n(*b), ty),
            Op::Un(o, a) => Key::Un(*o as u8, self.n(*a), ty),
            Op::Call { callee, args, takes, .. } if !takes.iter().any(|t| *t) && (self.pure_fn)(*callee) => Key::Call(*callee, args.iter().map(|a| self.n(*a)).collect(), ty),
            Op::Field { base, k, var: None, .. } => match self.field(*base, *k, 0) {
                (Src::At(r, k), false) => Key::Field(Root::Field(r.0, k), ty),
                _ => return None,
            },
            Op::Index(l, i, ..) => Key::Index(self.list(*l, 0).0, self.n(*i), ty),
            // (a union's variant and its fields: a node is not changed
            // but by a `with`, a value of its own; guarded `match` arms
            // test the variant and read its fields again, arm after arm)
            Op::Field { base, k, var: Some(w), .. } => Key::VField(self.get(*base).0, *w, *k, ty),
            Op::Tag(v) => Key::Tag(self.n(*v)),
            _ => return None,
        })
    }
}

/// Renames the values `op` reads itself (not inside its regions).
pub(crate) fn rename(op: &mut Op, m: &HashMap<Val, Val>) {
    if m.is_empty() {
        return;
    }
    let g = |v: &mut Val| {
        if let Some(n) = m.get(v) {
            *v = *n;
        }
    };
    fn tree(t: &mut crate::Tree, g: &dyn Fn(&mut Val)) {
        match t {
            crate::Tree::Leaf(v, _) | crate::Tree::Scalar(v) | crate::Tree::Iota(v) => g(v),
            crate::Tree::Int(_) | crate::Tree::Float(_) => {}
            crate::Tree::Bin(_, a, b) => {
                tree(a, g);
                tree(b, g);
            }
            crate::Tree::Un(_, a) | crate::Tree::Narrow(_, a) => tree(a, g),
            crate::Tree::Ast { uses, .. } => uses.iter_mut().for_each(|u| g(&mut u.1)),
        }
    }
    match op {
        Op::Int(_) | Op::Float(_) | Op::Bool(_) | Op::Unit | Op::Null | Op::Param(_) | Op::Take(_) => {}
        Op::Bin(_, a, b) | Op::Index(a, b, _, _) | Op::Set(a, _, b) | Op::GetAt(a, b) | Op::MapFind { map: a, key: b, .. } | Op::MapAt { map: a, entry: b, .. } => {
            g(a);
            g(b);
        }
        Op::SetAt(a, b, c) => {
            g(a);
            g(b);
            g(c);
        }
        Op::Un(_, a) | Op::Convert(a) | Op::Get(a, _) | Op::Part(a, _) | Op::Share(a) | Op::Len(a) | Op::Drop(a) | Op::Field { base: a, .. } | Op::Tag(a) | Op::IsOk(a) | Op::TextIs(a, _) | Op::Route(a, _) | Op::RouteSpans(a, _) | Op::Payload(a) | Op::Check(a, _) => g(a),
        Op::RouteCap(a, b, _) => {
            g(a);
            g(b);
        }
        Op::Record { fields, .. } => fields.iter_mut().for_each(g),
        Op::With { base, fields, changes, .. } => {
            g(base);
            fields.iter_mut().for_each(|f| g(&mut f.1));
            for (_, cs) in changes.iter_mut() {
                for c in cs.iter_mut() {
                    match c {
                        Change::Put(a, b) | Change::Fill(a, b) => {
                            g(a);
                            g(b);
                        }
                        Change::Push(a) | Change::Concat(a) | Change::Short(a) => g(a),
                    }
                }
            }
        }
        Op::Put { list, index, value, .. } => {
            g(list);
            g(index);
            g(value);
        }
        Op::Push { list, value, .. } | Op::Concat { list, value, .. } => {
            g(list);
            g(value);
        }
        Op::Join(ps) => {
            for p in ps.iter_mut() {
                match p {
                    crate::Piece::Whole(v) | crate::Piece::Num(v) | crate::Piece::Own(v) => g(v),
                    crate::Piece::Take(a, b) | crate::Piece::Drop(a, b) => {
                        g(a);
                        g(b);
                    }
                    crate::Piece::Part(a, b, c) => {
                        g(a);
                        g(b);
                        g(c);
                    }
                    crate::Piece::Map(t) => tree(t, &g),
                }
            }
        }
        Op::Reduce(_, t, _) | Op::Map(t) => tree(t, &g),
        Op::Call { args, .. } => args.iter_mut().for_each(g),
        Op::Make(xs) | Op::Pack { parts: xs, .. } => xs.iter_mut().for_each(g),
        Op::Embed { uses, .. } => uses.iter_mut().for_each(|u| g(&mut u.1)),
        Op::MapCell { map, key, default, uses, .. } => {
            g(map);
            g(key);
            if let Some(d) = default {
                g(d);
            }
            uses.iter_mut().for_each(|u| g(&mut u.1));
        }
        Op::If { cond, .. } => g(cond),
        Op::Loop { init, count, extra, .. } => {
            g(init);
            if let Some(c) = count {
                g(c);
            }
            extra.iter_mut().for_each(g);
        }
    }
}

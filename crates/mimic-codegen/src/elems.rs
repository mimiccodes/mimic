//! The range of the numbers a list of integers holds, for the whole
//! program: of each list parameter, each list field of a record type and
//! each function's list result, from every place one is made or handed on
//! (calls, record literals, `with`, maps, `put`, `push`, `concat`). A
//! matrix made by maps ending in `% p` holds 0 … p - 1, so a remainder of
//! its elements needs no sign correction and a product of two cannot
//! overflow.
//!
//! The facts are found together, by rounds, from nothing known: each round
//! joins what every site gives with the facts of the round before, until no
//! fact changes (a fact still growing after a few rounds becomes unknown).
//! A list the analysis cannot follow is unknown: a function used as a value
//! (anything may call it), one exported to C, a mutable variable, a
//! pattern's binding, a record type a decoder makes (`json::decode[T]`).

use mimic_check::types::{El, Key, Spec, Ty, id, obj_tid, tuple_elems};
use mimic_check::{FnId, FnKind, Program, Resolved};
use mimic_syntax::ast::{BinOp, Block, Expr, ExprKind, InterpPart, Stmt, Type, UnOp};
use mimic_syntax::glyphs::Prim;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use crate::range::{Range, binary};

/// What is known of a set of numbers: none seen yet, a range, or anything.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum E {
    Bot,
    R(i64, i64),
    Top,
}

impl E {
    fn join(self, o: E) -> E {
        match (self, o) {
            (E::Bot, x) | (x, E::Bot) => x,
            (E::R(a, b), E::R(c, d)) => E::R(a.min(c), b.max(d)),
            _ => E::Top,
        }
    }
    fn of(r: Option<Range>) -> E {
        r.map_or(E::Top, |(a, b)| E::R(a, b))
    }
    /// As a range a use may rely on (none seen: nothing known there).
    pub(crate) fn known(self) -> Option<Range> {
        match self {
            E::R(a, b) => Some((a, b)),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub(crate) enum FKey {
    Param(FnId, usize),
    /// a number parameter's own range (not a list's numbers)
    Num(FnId, usize),
    Field(u32, usize),
    Ret(FnId),
    /// a list part of a function's tuple result (`-> ([i64], i64)`)
    RetPart(FnId, usize),
    /// the state of a `settle` or `evolve` over a list (by expression):
    /// its start, joined with every step's
    Step(usize),
    /// a `let` of a list (by statement), as the code generator binds it
    Let(usize),
    /// a whole-number field of a record type of the program's own (its
    /// values, as `Field` for lists: from every literal and `with`)
    NumField(u32, usize),
}

/// The facts, by key.
#[derive(Default)]
pub(crate) struct Elems {
    pub(crate) facts: HashMap<FKey, E>,
    /// the prelude's `concat`s of two lists of whole numbers proven to
    /// give bytes only (by expression): one of bytes and one of i64 gives
    /// bytes in the code generator's second inference
    pub(crate) concats: HashSet<usize>,
    /// `let`s (by statement) of a list written out (`[a, b, c]`)
    pub(crate) literal_lets: HashSet<usize>,
    /// indexed assignments (by statement) whose value is proven a byte
    /// (or a list of bytes): the only writes a list stored as bytes for
    /// these facts' sake takes as it is (see `ByteSlots::stores`)
    pub(crate) stores: HashSet<usize>,
    /// numbers (by expression) written into a list by an indexed
    /// assignment or a `push` that these facts prove a byte: checked where
    /// they are written under `--verify-opt`, a wrong proof stopping the
    /// program there, named
    pub(crate) proven: HashSet<usize>,
}

impl Elems {
    pub(crate) fn get(&self, k: FKey) -> Option<Range> {
        self.facts.get(&k).copied().unwrap_or(E::Bot).known()
    }

    /// The lists of whole numbers proven to hold bytes only (every value
    /// made or handed there 0 … 255): `let`s, parameters, results and the
    /// list parts of tuple results, of the types `specs` gives them.
    pub(crate) fn byte_slots(&self, p: &Program, specs: &HashMap<Key, Rc<Spec>>) -> mimic_check::types::ByteSlots {
        let mut out = mimic_check::types::ByteSlots { concats: self.concats.clone(), stores: self.stores.clone(), ..Default::default() };
        // (the variables of lists of i64, not bytes, before any slot: one
        // a slot's bytes reach takes an indexed write not proven a byte
        // as a list of i64, `ByteSlots::wide`)
        for sp in specs.values() {
            for (k, t) in &sp.lets {
                if matches!(t, Ty::Arr(El::I64, _)) {
                    out.wide.insert(*k);
                }
            }
        }
        let byte = |k: FKey| matches!(self.facts.get(&k), Some(E::R(lo, hi)) if *lo >= 0 && *hi <= 255);
        // (a slot every specialisation of its function types as a list of
        // whole numbers)
        let all_ints = |f: FnId, pick: &dyn Fn(&Spec) -> Option<Ty>| {
            let mut any = false;
            for (k, s) in specs {
                if k.0 == f {
                    any = true;
                    if !matches!(pick(s), Some(t) if int_list(t)) {
                        return false;
                    }
                }
            }
            any
        };
        for k in self.facts.keys() {
            if !byte(*k) {
                continue;
            }
            match *k {
                // (a list written out, `let xs = [5 3 9]`: a short list kept
                // in registers as numbers, where it is made; as bytes it was
                // made a list of i64 there all the same, then read as bytes)
                FKey::Let(s) if self.literal_lets.contains(&s) => {}
                // (a list of a length known when compiling, short: kept in
                // registers as numbers where it is made, `⍳ 7 ¨ f`; bytes
                // would save nothing there)
                FKey::Let(s) => {
                    let typed: Vec<Ty> = specs.values().filter_map(|sp| sp.lets.get(&s).copied()).collect();
                    if !typed.is_empty() && typed.iter().all(|t| *t == Ty::Arr(El::I64, 0)) {
                        out.lets.insert(s);
                    }
                }
                FKey::Param(f, i) if all_ints(f, &|s| s.params.get(i).copied()) => {
                    out.params.insert((f, i));
                }
                FKey::Ret(f) if all_ints(f, &|s| Some(s.ret)) => {
                    out.rets.insert(f);
                }
                FKey::RetPart(f, j) if all_ints(f, &|s| match s.ret {
                    Ty::Tup(t) => tuple_elems(t).get(j).copied(),
                    _ => None,
                }) =>
                {
                    out.ret_parts.insert((f, j));
                }
                // a list field declared `[i64]` of the program's own record
                // type (the facts of any other are unknown already)
                FKey::Field(t, k) if p.types.get(t as usize).is_some_and(|d| d.decl.params.is_empty() && matches!(&d.decl.kind, mimic_syntax::ast::TypeKind::Record(fs) if fs.get(k).is_some_and(|(_, ft, _)| mimic_check::types::ann_in(p, d.module, ft) == Some(Ty::Arr(El::I64, 0))))) => {
                    out.fields.insert((t, k));
                }
                _ => {}
            }
        }
        out
    }
}

/// A list of integers (the element kinds a range applies to).
fn int_list(t: Ty) -> bool {
    matches!(t, Ty::Arr(El::I64, _))
}

#[derive(Clone)]
enum Bind {
    Num(E),
    List(E),
    /// a name bound to something else (it hides an outer name)
    Other,
    /// a `let mut` variable: never narrowed, nor its fields
    Mut,
}

struct Walk<'a> {
    p: &'a Program,
    old: &'a HashMap<FKey, E>,
    new: HashMap<FKey, E>,
    /// functions used as values, exported to C: their parameters unknown
    open_fns: &'a HashSet<FnId>,
    /// record types made elsewhere than in literals and `with`s
    open_types: &'a HashSet<u32>,
    fid: FnId,
    module: usize,
    spec: &'a Spec,
    specs: &'a HashMap<Key, Rc<Spec>>,
    /// the functions that added to each fact (their comparisons' numbers
    /// are where a growing fact is tried first: see [`analyse`])
    writers: HashMap<FKey, HashSet<FnId>>,
    /// the prelude's `concat`s and `push`es of whole numbers that give
    /// bytes only (by expression)
    concats: HashSet<usize>,
    /// indexed assignments of a byte (by statement): `Elems::stores`
    stores: HashSet<usize>,
    /// numbers proven a byte where they are written: `Elems::proven`
    proven: HashSet<usize>,
    /// the `let`s of lists walked so far in this function (name, statement)
    seen_lets: Vec<(String, usize)>,
}

const DEPTH: u32 = 4;

impl Walk<'_> {
    fn add(&mut self, k: FKey, e: E) {
        let cur = self.new.get(&k).copied().unwrap_or(E::Bot);
        self.new.insert(k, cur.join(e));
        self.writers.entry(k).or_default().insert(self.fid);
    }

    /// The key a narrowed field of a variable is kept under in `env`
    /// (`s.run`): of an immutable variable only (a record never changes).
    fn field_key(base: &Expr, name: &str, env: &[(String, Bind)]) -> Option<String> {
        let ExprKind::Path(p) = &base.kind else { return None };
        if p.len() != 1 || matches!(Self::lookup(env, &p[0]), None | Some(Bind::Mut)) {
            return None;
        }
        Some(format!("{}.{name}", p[0]))
    }

    /// A field's range narrowed by a condition, when bound after its
    /// variable last was (a later `let s` hides it).
    fn narrowed_field(base: &Expr, name: &str, env: &[(String, Bind)]) -> Option<E> {
        let key = Self::field_key(base, name, env)?;
        let ExprKind::Path(p) = &base.kind else { return None };
        let at = env.iter().rposition(|(m, _)| *m == key)?;
        let var = env.iter().rposition(|(m, _)| *m == p[0])?;
        match &env[at].1 {
            Bind::Num(r) if at > var => Some(*r),
            _ => None,
        }
    }

    /// The range of a whole-number field read, `s.run`: what a condition
    /// left it, else its type's fact.
    fn num_field(&self, e: &Expr, base: &Expr, name: &str, env: &[(String, Bind)]) -> E {
        if self.ty(e) != Ty::I64 {
            return E::Top;
        }
        if let Some(r) = Self::narrowed_field(base, name, env) {
            return r;
        }
        match self.ty(base) {
            Ty::Obj(t) if self.own_type(obj_tid(t) as u32) => match self.p.types.get(obj_tid(t)).and_then(|d| d.field_index(name)) {
                Some(k) => self.fact(FKey::NumField(obj_tid(t) as u32, k)),
                None => E::Top,
            },
            _ => E::Top,
        }
    }

    /// A record type of the program's own package that only its literals
    /// and `with`s make (not a decoder's, not one handed to or from C).
    fn own_type(&self, t: u32) -> bool {
        !self.open_types.contains(&t) && self.p.types.get(t as usize).is_some_and(|d| d.is_record() && self.p.mods[d.module].package == self.p.root_package)
    }

    fn fact(&self, k: FKey) -> E {
        self.old.get(&k).copied().unwrap_or(E::Bot)
    }

    fn ty(&self, e: &Expr) -> Ty {
        self.spec.exprs.get(&id(e)).copied().unwrap_or(Ty::Dyn)
    }

    fn lookup<'e>(env: &'e [(String, Bind)], n: &str) -> Option<&'e Bind> {
        env.iter().rev().find(|(m, _)| m == n).map(|(_, b)| b)
    }

    /// The user function a call names (not a variable).
    fn callee(&self, callee: &Expr, env: &[(String, Bind)]) -> Option<FnId> {
        let ExprKind::Path(path) = &callee.kind else { return None };
        if path.len() == 1 && Self::lookup(env, &path[0]).is_some() {
            return None;
        }
        match self.p.lookup(self.module, path) {
            Some(Resolved::Fn(f)) => Some(f),
            _ => None,
        }
    }

    fn std_named(&self, f: FnId, names: &[&str]) -> bool {
        let func = &self.p.fns[f];
        // (the prelude's built-ins: of a package other than the program's)
        names.contains(&func.name.as_str()) && self.p.mods[func.module].package != self.p.root_package
    }

    /// The numbers a condition leaves its variables when it holds
    /// (`holds`) or does not: `dr > ¯3 and dr < 2` leaves `dr` −2 … 1 in
    /// the branch it guards. Comparisons of a variable known to be a number
    /// with a number of known range, joined by `and` (when it holds) or
    /// `or` (when it does not); anything else narrows nothing. A branch no
    /// value can reach leaves its variable no numbers (it adds nothing).
    fn narrowed(&self, cond: &Expr, env: &[(String, Bind)], holds: bool, depth: u32) -> Vec<(String, Bind)> {
        let ExprKind::Binary { op, lhs, rhs } = &cond.kind else { return Vec::new() };
        match (op, holds) {
            (BinOp::And, true) | (BinOp::Or, false) => {
                let mut out = self.narrowed(lhs, env, holds, depth);
                let mut inner = env.to_vec();
                inner.extend(out.iter().cloned());
                out.extend(self.narrowed(rhs, &inner, holds, depth));
                return out;
            }
            (BinOp::And | BinOp::Or, _) => return Vec::new(),
            _ => {}
        }
        // (`x op c`, or `c op x` turned around)
        let flip = |o: BinOp| match o {
            BinOp::Lt => BinOp::Gt,
            BinOp::Le => BinOp::Ge,
            BinOp::Gt => BinOp::Lt,
            BinOp::Ge => BinOp::Le,
            o => o,
        };
        let var = |x: &Expr| match &x.kind {
            ExprKind::Path(p) if p.len() == 1 => match Self::lookup(env, &p[0]) {
                Some(Bind::Num(r)) => Some((p[0].clone(), *r)),
                _ => None,
            },
            // (a field of an immutable record variable: `s.run > 0`)
            ExprKind::Field { base, name } if self.ty(x) == Ty::I64 => Self::field_key(base, name, env).map(|k| (k, self.num(x, env, depth))),
            _ => None,
        };
        let (name, cur, op, other) = match (var(lhs), var(rhs)) {
            (Some((n, r)), _) => (n, r, *op, rhs),
            (None, Some((n, r))) => (n, r, flip(*op), lhs),
            _ => return Vec::new(),
        };
        let E::R(cl, ch) = self.num(other, env, depth) else { return Vec::new() };
        let (lo, hi) = match cur {
            E::R(a, b) => (a, b),
            E::Top => (i64::MIN, i64::MAX),
            E::Bot => return Vec::new(),
        };
        // the comparison as it is when the branch is taken
        let op = if holds {
            op
        } else {
            match op {
                BinOp::Lt => BinOp::Ge,
                BinOp::Le => BinOp::Gt,
                BinOp::Gt => BinOp::Le,
                BinOp::Ge => BinOp::Lt,
                BinOp::Ne => BinOp::Eq,
                BinOp::Eq => BinOp::Ne,
                _ => return Vec::new(),
            }
        };
        let (lo, hi) = match op {
            BinOp::Lt => (lo, hi.min(ch.saturating_sub(1))),
            BinOp::Le => (lo, hi.min(ch)),
            BinOp::Gt => (lo.max(cl.saturating_add(1)), hi),
            BinOp::Ge => (lo.max(cl), hi),
            BinOp::Eq => (lo.max(cl), hi.min(ch)),
            // (`x != c` at an end of x's range: one fewer there, as a
            // counter `run` that is never 62 where it is kept)
            BinOp::Ne if cl == ch && lo == cl && hi != cl => (lo + 1, hi),
            BinOp::Ne if cl == ch && hi == cl && lo != cl => (lo, hi - 1),
            _ => return Vec::new(),
        };
        let r = if lo > hi {
            E::Bot
        } else if lo == i64::MIN && hi == i64::MAX {
            E::Top
        } else {
            E::R(lo, hi)
        };
        vec![(name, Bind::Num(r))]
    }

    /// `env` with what `cond` leaves its variables in the branch taken
    /// when it holds (or does not).
    fn branch_env(&self, cond: &Expr, env: &[(String, Bind)], holds: bool, depth: u32) -> Vec<(String, Bind)> {
        let mut out = env.to_vec();
        out.extend(self.narrowed(cond, env, holds, depth));
        out
    }

    /// The range of a number.
    fn num(&self, e: &Expr, env: &[(String, Bind)], depth: u32) -> E {
        match &e.kind {
            ExprKind::Int(v) => E::R(*v, *v),
            ExprKind::Path(p) if p.len() == 1 => match Self::lookup(env, &p[0]) {
                Some(Bind::Num(r)) => *r,
                _ => E::Top,
            },
            ExprKind::Unary { op: UnOp::Neg, expr } => match self.num(expr, env, depth) {
                E::R(lo, hi) => match (hi.checked_neg(), lo.checked_neg()) {
                    (Some(a), Some(b)) => E::R(a, b),
                    _ => E::Top,
                },
                x => x,
            },
            ExprKind::Binary { op, lhs, rhs } => {
                let (a, b) = (self.num(lhs, env, depth), self.num(rhs, env, depth));
                // (`x % m` bounds the result by m alone)
                if a == E::Bot && !(*op == BinOp::Mod && matches!(b, E::R(..))) || b == E::Bot {
                    return E::Bot;
                }
                let opt = |x: E| match x {
                    E::R(l, h) => Some((l, h)),
                    _ => None,
                };
                E::of(binary(*op, opt(a), opt(b)))
            }
            ExprKind::Index { base, .. } => self.list(base, env, depth),
            ExprKind::Field { base, name } => self.num_field(e, base, name, env),
            ExprKind::Prim { prim: Prim::Len, .. } => E::R(0, i64::MAX),
            ExprKind::Block(b) => self.block_num(b, env, depth),
            ExprKind::If { cond, then, els: Some(els) } => self.block_num(then, &self.branch_env(cond, env, true, depth), depth).join(self.num(els, &self.branch_env(cond, env, false, depth), depth)),
            // a function of numbers: its body, its parameters the arguments'
            // ranges (`fn p() -> i64 { 1000000007 }`, `rotl(x, 7)` ending in
            // `& 0xFFFFFFFF`)
            ExprKind::Call { callee, args } if depth > 0 => {
                let Some(f) = self.callee(callee, env) else { return E::Top };
                let FnKind::User(d) = &self.p.fns[f].kind else { return E::Top };
                if d.params.len() != args.len() || self.p.mods[self.p.fns[f].module].package == "std" {
                    return E::Top;
                }
                let Some(k) = self.spec.calls.get(&id(e)) else { return E::Top };
                let mut fenv = Vec::new();
                for ((prm, a), t) in d.params.iter().zip(args).zip(&k.1) {
                    let b = match t {
                        Ty::I64 => Bind::Num(self.num(a, env, depth)),
                        _ => Bind::Other,
                    };
                    fenv.push((prm.name.clone(), b));
                }
                // (the callee's own types: its specialisation)
                let Some(spec) = self.specs.get(k) else { return E::Top };
                let w = Walk { module: self.p.fns[f].module, fid: f, spec, ..self.shallow() };
                w.block_num(&d.body, &fenv, depth - 1)
            }
            _ => E::Top,
        }
    }

    fn shallow(&self) -> Walk<'_> {
        Walk { p: self.p, old: self.old, new: HashMap::new(), open_fns: self.open_fns, open_types: self.open_types, fid: self.fid, module: self.module, spec: self.spec, specs: self.specs, writers: HashMap::new(), concats: HashSet::new(), stores: HashSet::new(), proven: HashSet::new(), seen_lets: Vec::new() }
    }

    /// What the parameter of `xs ¨ (x => …)` takes: `⍳ n`'s numbers, or a
    /// list of integers' (None: not numbers this walk follows).
    fn each_param(&self, xs: &Expr, env: &[(String, Bind)], depth: u32) -> Option<E> {
        match &xs.kind {
            ExprKind::Prim { prim: Prim::Iota, args: ia } => Some(self.iota(ia, env, depth)),
            _ if int_list(self.ty(xs)) => Some(self.list(xs, env, depth)),
            // (bytes: 0 … 255)
            _ if matches!(self.ty(xs), Ty::Arr(El::U8, _)) => Some(E::R(0, 255)),
            _ => None,
        }
    }

    /// The numbers of `⍳ n`: 0 … n - 1.
    fn iota(&self, args: &[Expr], env: &[(String, Bind)], depth: u32) -> E {
        match args.first().map(|n| self.num(n, env, depth)) {
            Some(E::R(_, h)) if h >= 1 => E::R(0, h - 1),
            Some(E::Bot) => E::Bot,
            _ => E::R(0, i64::MAX),
        }
    }

    fn block_num(&self, b: &Block, env: &[(String, Bind)], depth: u32) -> E {
        let mut env = env.to_vec();
        for s in &b.stmts {
            if !self.bind(s, &mut env, depth) {
                return E::Top;
            }
        }
        b.tail.as_ref().map_or(E::Top, |t| self.num(t, &env, depth))
    }

    fn block_list(&self, b: &Block, env: &[(String, Bind)], depth: u32) -> E {
        let mut env = env.to_vec();
        for s in &b.stmts {
            if !self.bind(s, &mut env, depth) {
                return E::Top;
            }
        }
        b.tail.as_ref().map_or(E::Top, |t| self.list(t, &env, depth))
    }

    /// A statement's bindings into `env` (false: one the walk cannot follow
    /// inside an expression).
    fn bind(&self, s: &Stmt, env: &mut Vec<(String, Bind)>, depth: u32) -> bool {
        match s {
            Stmt::Let { name, mutable, value, .. } => {
                let b = if *mutable {
                    Bind::Mut
                } else {
                    match self.ty(value) {
                        Ty::I64 => Bind::Num(self.num(value, env, depth)),
                        t if int_list(t) => Bind::List(self.list(value, env, depth)),
                        _ => Bind::Other,
                    }
                };
                env.push((name.clone(), b));
                true
            }
            Stmt::LetTuple { names, value, .. } => {
                let parts: Vec<Bind> = match &value.kind {
                    // (a part naming a variable the tuple binds reads the
                    // old one: evaluated before any is bound)
                    ExprKind::Tuple(xs) if xs.len() == names.len() => xs
                        .iter()
                        .map(|x| match self.ty(x) {
                            Ty::I64 => Bind::Num(self.num(x, env, depth)),
                            t if int_list(t) => Bind::List(self.list(x, env, depth)),
                            _ => Bind::Other,
                        })
                        .collect(),
                    // a tuple a call or an `if` gives: its list parts
                    _ => match self.ty(value) {
                        Ty::Tup(t) => tuple_elems(t)
                            .iter()
                            .enumerate()
                            .map(|(k, pt)| if int_list(*pt) { Bind::List(self.part(value, k, env, depth)) } else { Bind::Other })
                            .collect(),
                        _ => vec![Bind::Other; names.len()],
                    },
                };
                for (n, b) in names.iter().zip(parts) {
                    env.push((n.clone(), b));
                }
                true
            }
            Stmt::Expr(_) => true,
            _ => false,
        }
    }

    /// The range of the numbers of part `k` (a list) of a tuple `e`.
    fn part(&self, e: &Expr, k: usize, env: &[(String, Bind)], depth: u32) -> E {
        match &e.kind {
            ExprKind::Tuple(xs) => xs.get(k).map_or(E::Top, |x| if int_list(self.ty(x)) { self.list(x, env, depth) } else { E::Top }),
            ExprKind::Block(b) => {
                let mut env = env.to_vec();
                for s in &b.stmts {
                    if !self.bind(s, &mut env, depth) {
                        return E::Top;
                    }
                }
                b.tail.as_ref().map_or(E::Top, |t| self.part(t, k, &env, depth))
            }
            ExprKind::If { cond, then, els: Some(els) } => {
                let t = self.branch_env(cond, env, true, depth);
                let f = self.branch_env(cond, env, false, depth);
                let a = {
                    let mut env = t;
                    let mut ok = true;
                    for s in &then.stmts {
                        if !self.bind(s, &mut env, depth) {
                            ok = false;
                            break;
                        }
                    }
                    if ok { then.tail.as_ref().map_or(E::Top, |x| self.part(x, k, &env, depth)) } else { E::Top }
                };
                a.join(self.part(els, k, &f, depth))
            }
            ExprKind::Call { callee, .. } => match self.callee(callee, env) {
                Some(f) if matches!(self.p.fns[f].kind, FnKind::User(_)) && self.p.mods[self.p.fns[f].module].package != "std" => self.fact(FKey::RetPart(f, k)),
                _ => E::Top,
            },
            _ => E::Top,
        }
    }

    /// The numbers of the lists a list of lists holds: `xs ¨ (x => …)`
    /// whose function gives a list of integers (anything else unknown).
    fn inner_lists(&self, e: &Expr, env: &[(String, Bind)], depth: u32) -> E {
        let ExprKind::Prim { prim: Prim::Each, args } = &e.kind else { return E::Top };
        let (Some(xs), Some(f)) = (args.first(), args.get(1)) else { return E::Top };
        let ExprKind::Lambda { params, body } = &f.kind else { return E::Top };
        if params.len() != 1 || !int_list(self.ty(body)) {
            return E::Top;
        }
        let Some(pr) = self.each_param(xs, env, depth) else { return E::Top };
        let mut env = env.to_vec();
        env.push((params[0].clone(), Bind::Num(pr)));
        self.list(body, &env, depth)
    }

    /// The range of the numbers in a list.
    fn list(&self, e: &Expr, env: &[(String, Bind)], depth: u32) -> E {
        match &e.kind {
            ExprKind::Path(p) if p.len() == 1 => match Self::lookup(env, &p[0]) {
                Some(Bind::List(r)) => *r,
                _ => E::Top,
            },
            ExprKind::Array(xs) => xs.iter().fold(E::Bot, |a, x| a.join(self.num(x, env, depth))),
            ExprKind::Prim { prim: Prim::Iota, args } => self.iota(args, env, depth),
            // a part or a selection of a list: its numbers (`xs ⌿ counts`,
            // `xs ↑ n`, `xs ↓ n`)
            ExprKind::Prim { prim: Prim::Keep | Prim::Take | Prim::Drop, args } if args.len() == 2 && int_list(self.ty(&args[0])) => self.list(&args[0], env, depth),
            // `x ⥊ dims`: x's numbers, repeated (`0 ⥊ [64]`)
            ExprKind::Prim { prim: Prim::Reshape, args } if args.len() == 2 => match self.ty(&args[0]) {
                Ty::I64 => self.num(&args[0], env, depth),
                t if int_list(t) => self.list(&args[0], env, depth),
                _ => E::Top,
            },
            // `xs ¨ f` of a function of one number: its body, its parameter
            // the numbers of `xs` (as a call of it is followed)
            ExprKind::Prim { prim: Prim::Each, args } if args.len() == 2 && matches!(args[1].kind, ExprKind::Path(_)) && depth > 0 => {
                let Some(f) = self.callee(&args[1], env) else { return E::Top };
                let FnKind::User(d) = &self.p.fns[f].kind else { return E::Top };
                if d.params.len() != 1 || self.p.mods[self.p.fns[f].module].package == "std" {
                    return E::Top;
                }
                let Some(pr) = self.each_param(&args[0], env, depth) else { return E::Top };
                let Some(k) = self.specs.keys().find(|k| k.0 == f && k.1.len() == 1 && k.1[0] == Ty::I64) else { return E::Top };
                let Some(spec) = self.specs.get(k) else { return E::Top };
                if spec.ret != Ty::I64 {
                    return E::Top;
                }
                let w = Walk { module: self.p.fns[f].module, fid: f, spec, ..self.shallow() };
                w.block_num(&d.body, &[(d.params[0].name.clone(), Bind::Num(pr))], depth - 1)
            }
            ExprKind::Prim { prim: Prim::Each, args } if args.len() == 2 => {
                let ExprKind::Lambda { params, body } = &args[1].kind else { return E::Top };
                if params.len() != 1 {
                    return E::Top;
                }
                let Some(pr) = self.each_param(&args[0], env, depth) else { return E::Top };
                let mut env = env.to_vec();
                env.push((params[0].clone(), Bind::Num(pr)));
                self.num(body, &env, depth)
            }
            // (a record with its lists' lengths known has an id of its own:
            // its declared type's facts)
            ExprKind::Field { base, name } => match self.ty(base) {
                Ty::Obj(t) if !self.open_types.contains(&(obj_tid(t) as u32)) => match self.p.types.get(obj_tid(t)).and_then(|d| d.field_index(name)) {
                    Some(k) => self.fact(FKey::Field(obj_tid(t) as u32, k)),
                    None => E::Top,
                },
                _ => E::Top,
            },
            ExprKind::Block(b) => self.block_list(b, env, depth),
            ExprKind::Prim { prim: Prim::Settle | Prim::Evolve, args } if args.len() == 3 => self.fact(FKey::Step(id(e))).join(self.list(&args[0], env, depth)),
            ExprKind::If { cond, then, els: Some(els) } => self.block_list(then, &self.branch_env(cond, env, true, depth), depth).join(self.list(els, &self.branch_env(cond, env, false, depth), depth)),
            ExprKind::Call { callee, args } => {
                // `put`, `push`, `concat`: the prelude's (unless the program
                // has its own of that name)
                let own = self.callee(callee, env).filter(|f| self.p.mods[self.p.fns[*f].module].package == self.p.root_package);
                if own.is_none()
                    && let ExprKind::Path(path) = &callee.kind
                    && path.len() == 1
                    && Self::lookup(env, &path[0]).is_none()
                {
                    match (path[0].as_str(), args.len()) {
                        ("put", 3) => return self.list(&args[0], env, depth).join(self.num(&args[2], env, depth)),
                        // the numbers of the lists `xs ¨ (x => …)` makes
                        ("flatten", 1) => return self.inner_lists(&args[0], env, depth),
                        ("reverse" | "sort", 1) if int_list(self.ty(&args[0])) => return self.list(&args[0], env, depth),
                        ("push", 2) => return self.list(&args[0], env, depth).join(self.num(&args[1], env, depth)),
                        ("concat", 2) => {
                            let b = if int_list(self.ty(&args[1])) { self.list(&args[1], env, depth) } else { self.num(&args[1], env, depth) };
                            return self.list(&args[0], env, depth).join(b);
                        }
                        _ => {}
                    }
                }
                let Some(f) = self.callee(callee, env) else { return E::Top };
                if self.std_named(f, &["put"]) && args.len() == 3 {
                    return self.list(&args[0], env, depth).join(self.num(&args[2], env, depth));
                }
                if self.std_named(f, &["push"]) && args.len() == 2 {
                    return self.list(&args[0], env, depth).join(self.num(&args[1], env, depth));
                }
                if self.std_named(f, &["concat"]) && args.len() == 2 {
                    let b = if int_list(self.ty(&args[1])) { self.list(&args[1], env, depth) } else { self.num(&args[1], env, depth) };
                    return self.list(&args[0], env, depth).join(b);
                }
                if matches!(self.p.fns[f].kind, FnKind::User(_)) && self.p.mods[self.p.fns[f].module].package != "std" {
                    return self.fact(FKey::Ret(f));
                }
                E::Top
            }
            _ => E::Top,
        }
    }

    // ---- the sites: every expression and statement of a body ----

    fn visit_block(&mut self, b: &Block, env: &mut Vec<(String, Bind)>) {
        let n = env.len();
        for s in &b.stmts {
            self.visit_stmt(s, env);
        }
        if let Some(t) = &b.tail {
            self.visit(t, env);
        }
        env.truncate(n);
    }

    fn visit_stmt(&mut self, s: &Stmt, env: &mut Vec<(String, Bind)>) {
        match s {
            Stmt::Let { value, .. } | Stmt::LetTuple { value, .. } => {
                self.visit(value, env);
                if let Stmt::Let { mutable, value, .. } = s {
                    let e = if !*mutable && int_list(self.ty(value)) { self.list(value, env, DEPTH) } else { E::Top };
                    if std::env::var("MIMIC_ELEMS").is_ok_and(|v| v == "3") && int_list(self.ty(value)) && let Stmt::Let { name, .. } = s {
                        eprintln!("mimic: elems: let {name} in {}: {e:?}", self.p.fn_path(self.fid).join("::"));
                    }
                    self.add(FKey::Let(id(s)), e);
                    if let Stmt::Let { name, .. } = s
                        && int_list(self.ty(value))
                    {
                        // a list copied into a `let mut` of unknown kind
                        // before the slots (`let mut m = xs`, `m[k] = v` with
                        // `v` of unknown type): no slot converts what reaches
                        // it, so bytes there would stop at a number that is
                        // not one; the list copied stays a list of i64
                        if *mutable
                            && let ExprKind::Path(p) = &value.kind
                            && p.len() == 1
                            && matches!(self.spec.lets.get(&id(s)), Some(Ty::Arr(El::Dyn, _)) | Some(Ty::Dyn))
                        {
                            let src: Vec<usize> = self.seen_lets.iter().filter(|(n, _)| *n == p[0]).map(|x| x.1).collect();
                            for k in src {
                                self.add(FKey::Let(k), E::Top);
                            }
                        }
                        self.seen_lets.push((name.clone(), id(s)));
                    }
                }
                if !self.bind(s, env, DEPTH) {
                    env.push((String::new(), Bind::Other));
                }
            }
            Stmt::LetElse { name, value, els, .. } => {
                self.visit(value, env);
                self.visit_block(els, env);
                env.push((name.clone(), Bind::Other));
            }
            Stmt::Assign { name, index, value, .. } => {
                if let Some(i) = index {
                    self.visit(i, env);
                }
                self.visit(value, env);
                // (a variable assigned is a `let mut`: unknown already)
                let _ = name;
                // a byte (or a list of bytes) written into a list: one
                // stored as bytes takes it as it is
                if index.is_some() {
                    let t = self.ty(value);
                    let r = if t == Ty::I64 {
                        self.num(value, env, DEPTH)
                    } else if int_list(t) {
                        self.list(value, env, DEPTH)
                    } else {
                        E::Top
                    };
                    if matches!(r, E::R(lo, hi) if lo >= 0 && hi <= 255) {
                        self.stores.insert(id(s));
                        if t == Ty::I64 {
                            self.proven.insert(id(value));
                        }
                    }
                }
            }
            Stmt::Expr(e) => self.visit(e, env),
            Stmt::Return(Some(e), _) => {
                self.visit(e, env);
                self.result(e, env);
            }
            Stmt::Return(None, _) | Stmt::Break(_) => {}
            Stmt::While { cond, body, .. } => {
                self.visit(cond, env);
                self.visit_block(body, env);
            }
        }
    }

    /// `e` is what the function gives.
    fn result(&mut self, e: &Expr, env: &[(String, Bind)]) {
        let r = if int_list(self.spec.ret) { self.list(e, env, DEPTH) } else { E::Top };
        self.add(FKey::Ret(self.fid), r);
        // (a tuple's list parts, each)
        if let Ty::Tup(t) = self.spec.ret {
            for (k, pt) in tuple_elems(t).iter().enumerate() {
                if int_list(*pt) {
                    let r = self.part(e, k, env, DEPTH);
                    self.add(FKey::RetPart(self.fid, k), r);
                }
            }
        }
    }

    fn visit(&mut self, e: &Expr, env: &mut Vec<(String, Bind)>) {
        match &e.kind {
            ExprKind::Call { callee, args } => {
                for a in args {
                    self.visit(a, env);
                }
                // (a `concat` or `push` giving bytes: see `Elems::concats`)
                if args.len() == 2
                    && matches!(&callee.kind, ExprKind::Path(p) if p.len() == 1 && (p[0] == "concat" || p[0] == "push") && Self::lookup(env, &p[0]).is_none())
                    && self.callee(callee, env).is_none_or(|f| self.p.mods[self.p.fns[f].module].package != self.p.root_package)
                    && int_list(self.ty(&args[0]))
                    && (int_list(self.ty(&args[1])) || self.ty(&args[1]) == Ty::I64)
                    && matches!(self.list(e, env, DEPTH), E::R(lo, hi) if lo >= 0 && hi <= 255)
                {
                    self.concats.insert(id(e));
                    if self.ty(&args[1]) == Ty::I64 {
                        self.proven.insert(id(&args[1]));
                    }
                }
                if let Some(f) = self.callee(callee, env) {
                    if let Some(k) = self.spec.calls.get(&id(e)) {
                        for (i, a) in args.iter().enumerate() {
                            // (a specialisation given anything else: the
                            // parameter's numbers unknown in all of them)
                            let r = if k.1.get(i).is_some_and(|t| int_list(*t)) { self.list(a, env, DEPTH) } else { E::Top };
                            self.add(FKey::Param(f, i), r);
                            let n = if k.1.get(i) == Some(&Ty::I64) { self.num(a, env, DEPTH) } else { E::Top };
                            self.add(FKey::Num(f, i), n);
                        }
                    } else {
                        // a call the types did not resolve: its list
                        // arguments unknown
                        for i in 0..args.len() {
                            self.add(FKey::Param(f, i), E::Top);
                            self.add(FKey::Num(f, i), E::Top);
                        }
                    }
                } else {
                    self.visit(callee, env);
                }
            }
            ExprKind::Record { fields, .. } | ExprKind::With { fields, .. } => {
                if let ExprKind::With { base, .. } = &e.kind {
                    self.visit(base, env);
                }
                for (_, v, _) in fields {
                    self.visit(v, env);
                }
                // the record's declared type: of its id (a record with its
                // lists' lengths known has one of its own), else a literal's
                // name. Not known (a `with` on a value of unknown type): the
                // field unknown in every record type that has one so named
                let tid = match (self.ty(e), &e.kind) {
                    (Ty::Obj(t), _) => Some(obj_tid(t) as u32),
                    (_, ExprKind::Record { path, .. }) => match self.p.lookup(self.module, path) {
                        Some(Resolved::Type(t)) => Some(t as u32),
                        _ => None,
                    },
                    _ => None,
                };
                match tid {
                    Some(t) if self.p.types.get(t as usize).is_some_and(|d| d.is_record()) => {
                        for (name, v, _) in fields {
                            if let Some(k) = self.p.types[t as usize].field_index(name) {
                                // (`out: []`, of no element type of its own: no numbers)
                                let r = if int_list(self.ty(v)) || matches!(&v.kind, ExprKind::Array(xs) if xs.is_empty()) { self.list(v, env, DEPTH) } else { E::Top };
                                self.add(FKey::Field(t, k), r);
                                let n = if self.ty(v) == Ty::I64 { self.num(v, env, DEPTH) } else { E::Top };
                                self.add(FKey::NumField(t, k), n);
                            }
                        }
                    }
                    Some(_) => {}
                    None => {
                        for (name, _, _) in fields {
                            for (t, d) in self.p.types.iter().enumerate() {
                                if let Some(k) = d.field_index(name) {
                                    self.add(FKey::Field(t as u32, k), E::Top);
                                    self.add(FKey::NumField(t as u32, k), E::Top);
                                }
                            }
                        }
                    }
                }
            }
            // `xs ¨ (x => …)`: `x` takes the numbers of `xs`
            ExprKind::Prim { prim: Prim::Each, args } if args.len() == 2 && matches!(&args[1].kind, ExprKind::Lambda { params, .. } if params.len() == 1) => {
                self.visit(&args[0], env);
                let ExprKind::Lambda { params, body } = &args[1].kind else { unreachable!() };
                let b = match self.each_param(&args[0], env, DEPTH) {
                    Some(r) => Bind::Num(r),
                    None => Bind::Other,
                };
                env.push((params[0].clone(), b));
                self.visit(body, env);
                env.pop();
            }
            ExprKind::Lambda { params, body } => {
                let n = env.len();
                for p in params {
                    env.push((p.clone(), Bind::Other));
                }
                self.visit(body, env);
                env.truncate(n);
            }
            ExprKind::Block(b) | ExprKind::Unsafe(b) => self.visit_block(b, env),
            ExprKind::If { cond, then, els } => {
                self.visit(cond, env);
                // (each branch with what the condition leaves its variables)
                let mut t = self.branch_env(cond, env, true, DEPTH);
                self.visit_block(then, &mut t);
                if let Some(x) = els {
                    let mut f = self.branch_env(cond, env, false, DEPTH);
                    self.visit(x, &mut f);
                }
            }
            ExprKind::Match { scrut, arms } => {
                self.visit(scrut, env);
                for a in arms {
                    // (a pattern's bindings: unknown)
                    let n = env.len();
                    let mut names = Vec::new();
                    a.pat.bound_names(&mut names);
                    for b in names {
                        env.push((b, Bind::Other));
                    }
                    if let Some(g) = &a.guard {
                        self.visit(g, env);
                    }
                    self.visit(&a.body, env);
                    env.truncate(n);
                }
            }
            // `xs ▷ settle(s => …, done)`, `xs ▷ evolve(n, s => …)` over a
            // list of integers: the state's numbers are the start's joined
            // with every step's (a fixpoint over the rounds, as the other
            // facts), so the step sees them, not unknown ones
            ExprKind::Prim { prim: prim @ (Prim::Settle | Prim::Evolve), args } if args.len() == 3 && int_list(self.ty(&args[0])) => {
                for a in args {
                    if !matches!(a.kind, ExprKind::Lambda { .. }) {
                        self.visit(a, env);
                    }
                }
                let key = FKey::Step(id(e));
                let start = self.list(&args[0], env, DEPTH);
                let state = self.fact(key).join(start);
                let step = if *prim == Prim::Settle { &args[1] } else { &args[2] };
                let mut r = E::Top;
                match &step.kind {
                    ExprKind::Lambda { params, body } if params.len() == 1 => {
                        let n = env.len();
                        env.push((params[0].clone(), Bind::List(state)));
                        self.visit(body, env);
                        r = self.list(body, env, DEPTH);
                        env.truncate(n);
                    }
                    // a function named: its parameter takes the state
                    ExprKind::Path(_) => {
                        if let Some(f) = self.callee(step, env) {
                            self.add(FKey::Param(f, 0), state);
                            r = self.fact(FKey::Ret(f));
                        }
                    }
                    _ => self.visit(step, env),
                }
                // (`settle`'s `done`: it sees the state too)
                if *prim == Prim::Settle {
                    match &args[2].kind {
                        ExprKind::Lambda { params, body } if params.len() == 1 => {
                            let n = env.len();
                            env.push((params[0].clone(), Bind::List(state)));
                            self.visit(body, env);
                            env.truncate(n);
                        }
                        _ => self.visit(&args[2], env),
                    }
                }
                self.add(key, start.join(r));
            }
            ExprKind::Arms { params, body } => {
                for (_, x) in params {
                    self.visit(x, env);
                }
                let n = env.len();
                for (p, _) in params {
                    env.push((p.clone(), Bind::Other));
                }
                self.visit_block(body, env);
                env.truncate(n);
            }
            _ => {
                let mut kids = Vec::new();
                children(e, &mut kids);
                for c in kids {
                    self.visit(c, env);
                }
            }
        }
    }
}

/// Every name used other than as the function a call names (a function
/// passed as a value, or one a `¨`, `evolve` or `settle` applies).
fn named_as_values(e: &Expr, out: &mut Vec<Vec<String>>) {
    match &e.kind {
        ExprKind::Path(p) => out.push(p.clone()),
        ExprKind::Call { callee, args } => {
            if !matches!(callee.kind, ExprKind::Path(_)) {
                named_as_values(callee, out);
            }
            for a in args {
                named_as_values(a, out);
            }
        }
        _ => {
            let mut kids = Vec::new();
            children(e, &mut kids);
            for c in kids {
                named_as_values(c, out);
            }
        }
    }
}

/// The record types named as a type argument (`json::decode[User]`): made
/// by the runtime, their fields unknown.
fn type_args(e: &Expr, out: &mut HashSet<String>) {
    if let ExprKind::TypeArg(t) = &e.kind {
        let mut names = Vec::new();
        type_names(t, &mut names);
        out.extend(names);
    }
    let mut kids = Vec::new();
    children(e, &mut kids);
    for c in kids {
        type_args(c, out);
    }
}

fn type_names(t: &Type, out: &mut Vec<String>) {
    match t {
        Type::Named(n, _) => out.push(n.clone()),
        Type::App(n, ts, _) => {
            out.push(n.clone());
            ts.iter().for_each(|t| type_names(t, out));
        }
        Type::Array(t, _) | Type::Sized(t, _, _) | Type::Shaped(t, _, _) | Type::Ptr(t, _) => type_names(t, out),
        Type::Map(a, b, _) => {
            type_names(a, out);
            type_names(b, out);
        }
        Type::Tuple(ts, _) => ts.iter().for_each(|t| type_names(t, out)),
        Type::Fn(ts, r, _) => {
            ts.iter().for_each(|t| type_names(t, out));
            if let Some(r) = r {
                type_names(r, out);
            }
        }
    }
}

/// The expressions directly inside `e` (a block's: its statements' values
/// and its tail).
fn children<'e>(e: &'e Expr, out: &mut Vec<&'e Expr>) {
    let block = |b: &'e Block, out: &mut Vec<&'e Expr>| {
        for s in &b.stmts {
            match s {
                Stmt::Let { value, .. } | Stmt::LetTuple { value, .. } | Stmt::Expr(value) | Stmt::LetElse { value, .. } => out.push(value),
                Stmt::Assign { index, value, .. } => {
                    out.extend(index.iter());
                    out.push(value);
                }
                Stmt::Return(Some(x), _) => out.push(x),
                Stmt::While { cond, body, .. } => {
                    out.push(cond);
                    out.extend(body.stmts.iter().filter_map(|s| if let Stmt::Expr(x) = s { Some(x) } else { None }));
                    out.extend(body.tail.as_deref());
                }
                _ => {}
            }
        }
        out.extend(b.tail.as_deref());
    };
    match &e.kind {
        ExprKind::Int(_) | ExprKind::Float(_) | ExprKind::Str(_) | ExprKind::Bool(_) | ExprKind::Path(_) | ExprKind::OpRef(_) | ExprKind::TypeArg(_) => {}
        ExprKind::Array(xs) | ExprKind::Tuple(xs) | ExprKind::Prim { args: xs, .. } => out.extend(xs.iter()),
        ExprKind::Call { callee, args } => {
            out.push(callee);
            out.extend(args.iter());
        }
        ExprKind::Index { base, index } => {
            out.push(base);
            out.push(index);
        }
        ExprKind::Unary { expr, .. } | ExprKind::Field { base: expr, .. } | ExprKind::Named { value: expr, .. } => out.push(expr),
        ExprKind::Lambda { body, .. } => out.push(body),
        ExprKind::Binary { lhs, rhs, .. } => {
            out.push(lhs);
            out.push(rhs);
        }
        ExprKind::Record { fields, .. } => out.extend(fields.iter().map(|(_, x, _)| x)),
        ExprKind::With { base, fields } => {
            out.push(base);
            out.extend(fields.iter().map(|(_, x, _)| x));
        }
        ExprKind::Match { scrut, arms } => {
            out.push(scrut);
            for a in arms {
                out.extend(a.guard.iter());
                out.push(&a.body);
            }
        }
        ExprKind::Interp(parts) => out.extend(parts.iter().filter_map(|p| if let InterpPart::Expr(x) = p { Some(x) } else { None })),
        ExprKind::If { cond, then, els } => {
            out.push(cond);
            block(then, out);
            out.extend(els.as_deref());
        }
        ExprKind::Block(b) | ExprKind::Unsafe(b) => block(b, out),
        ExprKind::Arms { params, body } => {
            out.extend(params.iter().map(|(_, x)| x));
            block(body, out);
        }
        ExprKind::Map(kvs) => kvs.iter().for_each(|(k, v)| {
            out.push(k);
            out.push(v);
        }),
    }
}

/// Where a growing range's ends stop (see `analyse`).
const HIGHS: [i64; 7] = [0, 255, 65_535, 0x7FFF_FFFF, 0xFFFF_FFFF, 0x7FFF_FFFF_FFFF, i64::MAX - 1];
const LOWS: [i64; 6] = [0, -128, -32_768, -0x8000_0000, -0x8000_0000_0000, i64::MIN];

/// The facts of the whole program.
pub(crate) fn analyse(p: &Program, specs: &HashMap<Key, Rc<Spec>>) -> Elems {
    // functions named as values anywhere (each name resolved where it is
    // written; a local variable of the same name counts too), and type
    // arguments
    let mut open_fns: HashSet<FnId> = HashSet::new();
    let mut open_types: HashSet<u32> = HashSet::new();
    for f in &p.fns {
        if let FnKind::User(d) = &f.kind {
            let b = Expr { kind: ExprKind::Block(d.body.clone()), span: d.body.span };
            let mut paths = Vec::new();
            named_as_values(&b, &mut paths);
            for path in paths {
                if let Some(Resolved::Fn(g)) = p.lookup(f.module, &path) {
                    open_fns.insert(g);
                }
            }
            let mut targs = HashSet::new();
            type_args(&b, &mut targs);
            // (a type argument resolved where it is written: a generic
            // parameter `S` of another module is not this program's `S`)
            for name in targs {
                let path: Vec<String> = name.split("::").map(str::to_string).collect();
                if let Some(Resolved::Type(t)) = p.lookup(f.module, &path) {
                    open_types.insert(t as u32);
                }
            }
        }
    }
    for (i, f) in p.fns.iter().enumerate() {
        if matches!(&f.kind, FnKind::User(d) if d.export_c) {
            open_fns.insert(i);
        }
        // (a record handed to or from C, or made by the runtime: its
        // fields are not only what literals and `with`s write)
        let mut names = Vec::new();
        match &f.kind {
            FnKind::User(d) if d.export_c => {
                d.params.iter().filter_map(|q| q.ty.as_ref()).for_each(|t| type_names(t, &mut names));
                d.ret.iter().for_each(|t| type_names(t, &mut names));
            }
            FnKind::Extern { decl, .. } => {
                decl.params.iter().for_each(|(_, t)| type_names(t, &mut names));
                decl.ret.iter().for_each(|t| type_names(t, &mut names));
            }
            _ => {}
        }
        for name in names {
            let path: Vec<String> = name.split("::").map(str::to_string).collect();
            if let Some(Resolved::Type(t)) = p.lookup(f.module, &path) {
                open_types.insert(t as u32);
            }
        }
    }
    // the numbers each function tests equal or not (`run == 62`), one
    // either side too: where a fact it adds to that is still growing is tried
    // first, so a counter reset at 62 is found to stay at 0 … 61
    let mut marks: HashMap<FnId, Vec<i64>> = HashMap::new();
    for (i, f) in p.fns.iter().enumerate() {
        if let FnKind::User(d) = &f.kind {
            let b = Expr { kind: ExprKind::Block(d.body.clone()), span: d.body.span };
            let mut out = Vec::new();
            b.walk(&mut |e| {
                // (`<` and the like narrow a branch whatever the range,
                // so a fact stops growing at them by itself; `==` and `!=`
                // only at an end of the range)
                if let ExprKind::Binary { op: BinOp::Eq | BinOp::Ne, lhs, rhs } = &e.kind {
                    for x in [lhs, rhs] {
                        let c = match &x.kind {
                            ExprKind::Int(c) => Some(*c),
                            ExprKind::Unary { op: UnOp::Neg, expr } => match expr.kind {
                                ExprKind::Int(c) => c.checked_neg(),
                                _ => None,
                            },
                            _ => None,
                        };
                        if let Some(c) = c {
                            out.extend([c.saturating_sub(1), c, c.saturating_add(1)]);
                        }
                    }
                }
            });
            out.sort_unstable();
            out.dedup();
            marks.insert(i, out);
        }
    }
    let mut writers: HashMap<FKey, HashSet<FnId>> = HashMap::new();
    let mut concats: HashSet<usize> = HashSet::new();
    let mut stores: HashSet<usize> = HashSet::new();
    let mut proven: HashSet<usize> = HashSet::new();
    // (how often each fact was widened to a function's number: a few
    // times, then to the fixed bounds only, so the rounds stay few)
    let mut tried: HashMap<FKey, u32> = HashMap::new();
    // (the order does not matter: facts only join)
    let keys: Vec<&Key> = specs.keys().filter(|k| matches!(p.fns[k.0].kind, FnKind::User(_))).collect();
    let mut facts: HashMap<FKey, E> = HashMap::new();
    let mut settled = false;
    for round in 0..48 {
        let mut new: HashMap<FKey, E> = HashMap::new();
        for k in &keys {
            let FnKind::User(d) = &p.fns[k.0].kind else { continue };
            let spec = &specs[*k];
            let mut w = Walk { p, old: &facts, new: std::mem::take(&mut new), open_fns: &open_fns, open_types: &open_types, fid: k.0, module: p.fns[k.0].module, spec, specs, writers: std::mem::take(&mut writers), concats: std::mem::take(&mut concats), stores: std::mem::take(&mut stores), proven: std::mem::take(&mut proven), seen_lets: Vec::new() };
            let mut env: Vec<(String, Bind)> = Vec::new();
            for (i, prm) in d.params.iter().enumerate() {
                let t = spec.params.get(i).copied().unwrap_or(Ty::Dyn);
                let fact = |key: FKey| if open_fns.contains(&k.0) { E::Top } else { facts.get(&key).copied().unwrap_or(E::Bot) };
                let b = if int_list(t) {
                    Bind::List(fact(FKey::Param(k.0, i)))
                } else if t == Ty::I64 {
                    Bind::Num(fact(FKey::Num(k.0, i)))
                } else {
                    Bind::Other
                };
                env.push((prm.name.clone(), b));
            }
            w.visit_block(&d.body, &mut env);
            // the body's value
            if let Some(t) = &d.body.tail {
                let mut env2 = env.clone();
                for s in &d.body.stmts {
                    if !w.bind(s, &mut env2, DEPTH) {
                        env2.push((String::new(), Bind::Other));
                    }
                }
                w.result(t, &env2);
            }
            for (i, _) in d.params.iter().enumerate() {
                if open_fns.contains(&k.0) {
                    w.add(FKey::Param(k.0, i), E::Top);
                    w.add(FKey::Num(k.0, i), E::Top);
                }
            }
            new = w.new;
            writers = w.writers;
            concats = w.concats;
            stores = w.stores;
            proven = w.proven;
        }
        for t in &open_types {
            for k in 0..64 {
                for key in [FKey::Field(*t, k), FKey::NumField(*t, k)] {
                    if new.contains_key(&key) {
                        new.insert(key, E::Top);
                    }
                }
            }
        }
        // a fact still growing after a few rounds: each end that moved
        // widened to the next of a few bounds (a byte, 16 and 32 bits), so
        // `(x + y) & 0xFFFFFFFF` settles at 0 … 2³² - 1; past those, unknown
        if round >= 4 {
            for (k, v) in new.iter_mut() {
                if let (Some(E::R(ol, oh)), E::R(nl, nh)) = (facts.get(k).copied(), *v) {
                    // (the nearest of its writers' numbers past the new
                    // end, when nearer than the fixed bound)
                    let n = tried.entry(*k).or_insert(0);
                    let own: Vec<i64> = if *n < 3 { writers.get(k).into_iter().flatten().filter_map(|f| marks.get(f)).flatten().copied().collect() } else { Vec::new() };
                    let mut moved = false;
                    let lo = if nl < ol {
                        moved = true;
                        let fixed = LOWS.iter().copied().find(|&b| b <= nl);
                        own.iter().copied().filter(|&b| b <= nl).max().into_iter().chain(fixed).max()
                    } else {
                        Some(ol)
                    };
                    let hi = if nh > oh {
                        moved = true;
                        let fixed = HIGHS.iter().copied().find(|&b| b >= nh);
                        own.iter().copied().filter(|&b| b >= nh).min().into_iter().chain(fixed).min()
                    } else {
                        Some(oh)
                    };
                    if moved {
                        *n += 1;
                    }
                    *v = match (lo, hi) {
                        (Some(l), Some(h)) => E::R(l, h),
                        _ => E::Top,
                    };
                } else if facts.get(k).is_some_and(|o| *o != E::Bot) && facts.get(k) != Some(v) {
                    *v = E::Top;
                }
            }
        }
        if new == facts {
            settled = true;
            break;
        }
        facts = new;
        // (each round's own: the last round's are of the facts settled)
        concats.clear();
        stores.clear();
        proven.clear();
    }
    if !settled {
        return Elems::default();
    }
    if std::env::var("MIMIC_ELEMS").is_ok() {
        let name = |f: FnId| p.fn_path(f).join("::");
        let mut lines: Vec<String> = facts
            .iter()
            .filter(|(_, v)| matches!(v, E::R(..)) || std::env::var("MIMIC_ELEMS").is_ok_and(|x| x == "2"))
            .map(|(k, v)| match k {
                FKey::Param(f, i) => format!("param {} #{i}: {v:?}", name(*f)),
                FKey::Num(f, i) => format!("number {} #{i}: {v:?}", name(*f)),
                FKey::Field(t, k) => format!("field {}.{k}: {v:?}", p.types.get(*t as usize).map_or("?", |d| d.name.as_str())),
                FKey::NumField(t, k) => format!("number field {}.{k}: {v:?}", p.types.get(*t as usize).map_or("?", |d| d.name.as_str())),
                FKey::Ret(f) => format!("result {}: {v:?}", name(*f)),
                FKey::RetPart(f, k) => format!("result {} part {k}: {v:?}", name(*f)),
                FKey::Let(_) | FKey::Step(_) => String::new(),
            })
            .filter(|l| !l.is_empty() && !l.contains("std::"))
            .collect();
        lines.sort();
        for l in lines {
            eprintln!("mimic: elems: {l}");
        }
    }
    // (`let`s of lists written out)
    let mut literal_lets = HashSet::new();
    for f in &p.fns {
        if let FnKind::User(d) = &f.kind {
            let mut visit = |blk: &Block| {
                for st in &blk.stmts {
                    if let Stmt::Let { value, .. } = st
                        && matches!(value.kind, ExprKind::Array(_))
                    {
                        literal_lets.insert(id(st));
                    }
                }
            };
            visit(&d.body);
            d.body.walk(&mut |e| match &e.kind {
                ExprKind::Block(x) | ExprKind::Unsafe(x) => visit(x),
                ExprKind::If { then, .. } => visit(then),
                _ => {}
            });
        }
    }
    Elems { facts, concats, literal_lets, stores, proven }
}

/// Where a list leaves a slot for a place that holds numbers of eight
/// bytes: a variable, parameter or call result given as a record's field
/// (a literal or `with`) whose declared type is not `[u8]` and that is not
/// stored as bytes itself (`byte_fields`). A slot read
/// there is converted at every store (`bench/traffic`: the speeds of a
/// step, a list of bytes, stored into the road's `v: [i64]` at every step).
pub(crate) fn outflows(p: &Program, specs: &HashMap<Key, Rc<Spec>>, byte_fields: &HashSet<(u32, usize)>) -> Vec<(Cross, Key, usize)> {
    fn lets_in(b: &Block, out: &mut HashMap<String, HashSet<usize>>) {
        for st in &b.stmts {
            match st {
                Stmt::Let { name, .. } => {
                    out.entry(name.clone()).or_default().insert(id(st));
                }
                Stmt::While { body, .. } | Stmt::LetElse { els: body, .. } => lets_in(body, out),
                _ => {}
            }
        }
    }
    let mut out = Vec::new();
    for (k, s) in specs {
        let FnKind::User(d) = &p.fns[k.0].kind else { continue };
        let mut lets: HashMap<String, HashSet<usize>> = HashMap::new();
        lets_in(&d.body, &mut lets);
        d.body.walk(&mut |e| {
            if let ExprKind::Block(b) | ExprKind::Unsafe(b) | ExprKind::If { then: b, .. } | ExprKind::Arms { body: b, .. } = &e.kind {
                lets_in(b, &mut lets);
            }
        });
        d.body.walk(&mut |e| {
            let fields = match &e.kind {
                ExprKind::Record { fields, .. } => fields,
                ExprKind::With { fields, .. } => fields,
                _ => return,
            };
            let Some(Ty::Obj(o)) = s.exprs.get(&id(e)).copied() else { return };
            let td = &p.types[obj_tid(o)];
            let mimic_syntax::ast::TypeKind::Record(decl) = &td.decl.kind else { return };
            for (name, v, _) in fields {
                let Some(j) = decl.iter().position(|(n, _, _)| n == name) else { continue };
                let ft = &decl[j].1;
                if byte_fields.contains(&(obj_tid(o) as u32, j)) || matches!(mimic_check::types::ann_in(p, td.module, ft), Some(Ty::Arr(El::U8, _))) {
                    continue;
                }
                match &v.kind {
                    ExprKind::Path(x) if x.len() == 1 => {
                        for st in lets.get(&x[0]).into_iter().flatten() {
                            out.push((Cross::Let(*st), k.clone(), id(v)));
                        }
                        if let Some(i) = d.params.iter().position(|q| q.name == x[0]) {
                            out.push((Cross::Param(k.0, i), k.clone(), id(v)));
                        }
                    }
                    ExprKind::Call { .. } => {
                        if let Some(ck) = s.calls.get(&id(v)) {
                            out.push((Cross::Ret(ck.0), k.clone(), id(v)));
                        }
                    }
                    _ => {}
                }
            }
        });
    }
    out
}

/// Where a list crosses into a slot: a call's argument into a parameter, a
/// function's value (its body's last expression, a `return`) out as its
/// result, a `let`'s value into its variable.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub(crate) enum Cross {
    Param(FnId, usize),
    Ret(FnId),
    /// a `let`'s value (keyed by the statement, as the checker's lets)
    Let(usize),
    /// part `k` of a function's tuple result (the whole tuple crossing)
    RetPart(FnId, usize),
    /// a value written into a record's field (type, position): in a
    /// literal or a `with`
    Field(u32, usize),
}

/// Every crossing of `specs`, with the specialisation it is in and the
/// expression crossing. (A `return` in a lambda is counted as its
/// function's: a slot is only ever dropped for it.)
pub(crate) fn crossings(p: &Program, specs: &HashMap<Key, Rc<Spec>>) -> Vec<(Cross, Key, usize)> {
    let mut out = Vec::new();
    for (k, s) in specs {
        let FnKind::User(d) = &p.fns[k.0].kind else { continue };
        // (each returned value, and the parts of a tuple written out)
        let ret = |e: &Expr| -> (usize, Vec<usize>) {
            match &e.kind {
                ExprKind::Tuple(xs) => (id(e), xs.iter().map(id).collect()),
                _ => (id(e), Vec::new()),
            }
        };
        let mut rets: Vec<(usize, Vec<usize>)> = Vec::new();
        let mut lets: Vec<(usize, usize)> = Vec::new();
        let scan = |b: &Block, rets: &mut Vec<(usize, Vec<usize>)>, lets: &mut Vec<(usize, usize)>| {
            let mut one = |st: &Stmt| match st {
                Stmt::Return(Some(e), _) => rets.push(ret(e)),
                // (a value built where it is bound, a map, a range, a
                // literal, is built as the slot's bytes; one handed on, a
                // call's result, a variable, a choice of lists, is converted)
                Stmt::Let { value, .. } if !matches!(value.kind, ExprKind::Prim { .. } | ExprKind::Array(_)) => lets.push((id(st), id(value))),
                _ => {}
            };
            for st in &b.stmts {
                one(st);
                if let Stmt::While { body, .. } | Stmt::LetElse { els: body, .. } = st {
                    body.stmts.iter().for_each(&mut one);
                }
            }
        };
        scan(&d.body, &mut rets, &mut lets);
        if let Some(t) = &d.body.tail {
            rets.push(ret(t));
        }
        d.body.walk(&mut |e| {
            match &e.kind {
                ExprKind::Call { args, .. } => {
                    if let Some(ck) = s.calls.get(&id(e)) {
                        for (i, a) in args.iter().enumerate() {
                            out.push((Cross::Param(ck.0, i), k.clone(), id(a)));
                        }
                    }
                }
                ExprKind::Record { fields, .. } | ExprKind::With { fields, .. } => {
                    let tid = match (s.exprs.get(&id(e)), &e.kind) {
                        (Some(Ty::Obj(t)), _) => Some(obj_tid(*t)),
                        (_, ExprKind::Record { path, .. }) => match p.lookup(p.fns[k.0].module, path) {
                            Some(Resolved::Type(t)) => Some(t),
                            _ => None,
                        },
                        _ => None,
                    };
                    for (name, v, _) in fields {
                        // (`out: []` is made as the field's list)
                        if matches!(&v.kind, ExprKind::Array(xs) if xs.is_empty()) {
                            continue;
                        }
                        match tid.and_then(|t| Some((t, p.types.get(t)?.field_index(name)?))) {
                            Some((t, j)) => out.push((Cross::Field(t as u32, j), k.clone(), id(v))),
                            // (a record of a type not known: every field so named)
                            None => {
                                for (t, d) in p.types.iter().enumerate() {
                                    if let Some(j) = d.field_index(name) {
                                        out.push((Cross::Field(t as u32, j), k.clone(), usize::MAX));
                                    }
                                }
                            }
                        }
                    }
                }
                ExprKind::If { then, .. } => scan(then, &mut rets, &mut lets),
                ExprKind::Block(b) | ExprKind::Unsafe(b) => scan(b, &mut rets, &mut lets),
                _ => {}
            }
        });
        let parts = match s.ret {
            Ty::Tup(t) => tuple_elems(t).len(),
            _ => 0,
        };
        for (r, xs) in rets {
            out.push((Cross::Ret(k.0), k.clone(), r));
            for j in 0..parts {
                // (a tuple written out: its part, else the whole tuple)
                let x = if xs.len() == parts { xs[j] } else { r };
                out.push((Cross::RetPart(k.0, j), k.clone(), x));
            }
        }
        for (st, v) in lets {
            out.push((Cross::Let(st), k.clone(), v));
        }
    }
    out
}

/// The lists written out (`[c]`, `[x y]`) that are all a byte slot is
/// handed at one crossing (each value an `if`, a `match` or a block can
/// give, `[]` too): typed `[u8]` in the second inference
/// (`ByteSlots::literals`), so each is made as bytes where it is written,
/// not made of i64s and converted where it crosses (`bench/diff`: a line
/// edited, `[line]`, returned into a list of bytes). Whatever is in a
/// slot was proven a byte, so its numbers are.
pub(crate) fn slot_literals(p: &Program, specs: &HashMap<Key, Rc<Spec>>, slots: &mimic_check::types::ByteSlots) -> HashSet<usize> {
    fn tails<'e>(e: &'e Expr, out: &mut Vec<&'e Expr>) {
        match &e.kind {
            ExprKind::If { then, els: Some(els), .. } => {
                match &then.tail {
                    Some(t) => tails(t, out),
                    None => out.push(e),
                }
                tails(els, out);
            }
            ExprKind::Block(b) | ExprKind::Unsafe(b) => match &b.tail {
                Some(t) => tails(t, out),
                None => out.push(e),
            },
            ExprKind::Match { arms, .. } => arms.iter().for_each(|a| tails(&a.body, out)),
            _ => out.push(e),
        }
    }
    // (a value of a length known when compiling, `[c]` alone, is kept in
    // registers, which beats a list of bytes on the heap: not these)
    let wanted: HashSet<usize> = crossings(p, specs)
        .into_iter()
        .filter(|(_, k, e)| matches!(specs.get(k).and_then(|s| s.exprs.get(e)), Some(Ty::Arr(_, 0))))
        .filter(|(c, _, _)| match *c {
            Cross::Param(f, i) => slots.params.contains(&(f, i)),
            Cross::Ret(f) => slots.rets.contains(&f),
            Cross::Let(st) => slots.lets.contains(&st),
            Cross::RetPart(f, j) => slots.ret_parts.contains(&(f, j)),
            Cross::Field(t, j) => slots.fields.contains(&(t, j)),
        })
        .map(|(_, _, e)| e)
        .collect();
    let mut out = HashSet::new();
    if wanted.is_empty() {
        return out;
    }
    for f in &p.fns {
        let FnKind::User(d) = &f.kind else { continue };
        d.body.walk(&mut |e| {
            if !wanted.contains(&id(e)) {
                return;
            }
            let mut ts = Vec::new();
            tails(e, &mut ts);
            // (a list of numbers written alone is made once for the whole
            // program: left so, `md5`'s table of shifts)
            let written = |t: &Expr| matches!(&t.kind, ExprKind::Array(xs) if xs.iter().all(|x| matches!(x.kind, ExprKind::Int(_))));
            if ts.iter().all(|t| matches!(t.kind, ExprKind::Array(_))) && !ts.iter().any(|t| written(t) && matches!(&t.kind, ExprKind::Array(xs) if !xs.is_empty())) {
                out.extend(ts.iter().filter(|t| matches!(&t.kind, ExprKind::Array(xs) if !xs.is_empty())).map(|t| id(*t)));
            }
        });
    }
    out
}

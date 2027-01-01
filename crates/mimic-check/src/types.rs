//! Static type inference with per-call-site specialisation.
//!
//! Every function is analysed once per combination of argument types it is
//! called with (a *specialisation*), the way C++ templates and Rust generics
//! are compiled. Within a specialisation every expression gets a [`Ty`].
//! Scalars (`i64`, `f64`, `bool`) can then live in CPU registers; anything
//! that cannot be known statically is [`Ty::Dyn`] and stays a boxed runtime
//! value, so behaviour is identical to the dynamic semantics.
//!
//! Recursion is solved by fixpoint iteration: return types start at
//! [`Ty::Never`] (no information yet) and are joined upwards until stable.

use crate::{type_path, FileDiag, FnId, FnKind, ModId, Program, Resolved};
use mimic_syntax::ast::*;
use mimic_syntax::codes as C;
use mimic_syntax::glyphs::Prim;
use mimic_syntax::{Diag, Span};
use std::borrow::Borrow;
use std::collections::{HashMap, HashSet};
use std::hash::Hash;
use std::sync::{Arc, LazyLock, RwLock};

/// A quick hash for the compiler's own tables (ids, types, keys of
/// specialisations): a multiply and a rotate per word, as rustc's. The
/// standard one resists chosen keys, which these are not, and was a tenth
/// of checking's time.
#[derive(Default, Clone, Copy)]
pub(crate) struct Quick(u64);

impl Quick {
    fn add(&mut self, x: u64) {
        self.0 = (self.0.rotate_left(5) ^ x).wrapping_mul(0x51_7c_c1_b7_27_22_0a_95);
    }
}

impl std::hash::Hasher for Quick {
    fn finish(&self) -> u64 {
        self.0
    }
    fn write(&mut self, bytes: &[u8]) {
        let (words, rest) = bytes.as_chunks::<8>();
        for w in words {
            self.add(u64::from_le_bytes(*w));
        }
        if !rest.is_empty() {
            let mut w = [0u8; 8];
            w[..rest.len()].copy_from_slice(rest);
            self.add(u64::from_le_bytes(w));
        }
    }
    fn write_u8(&mut self, x: u8) {
        self.add(x as u64);
    }
    fn write_u32(&mut self, x: u32) {
        self.add(x as u64);
    }
    fn write_u64(&mut self, x: u64) {
        self.add(x);
    }
    fn write_usize(&mut self, x: usize) {
        self.add(x as u64);
    }
}

/// A map hashed with [`Quick`].
pub(crate) type QuickMap<K, V> = HashMap<K, V, std::hash::BuildHasherDefault<Quick>>;

/// [`Quick`] for the compiler's maps keyed by addresses ([`id`]) and names:
/// its word folded as [`Quick`] folds it, then turned so the bits the
/// multiply mixed best pick the bucket (an address's low bits are zero, and
/// a product keeps them zero). The standard hash, which resists chosen keys
/// these are not, was an eighth of checking's instructions (a 100k-line
/// program: 0.86 of 6.9 G, 2027-01-02).
#[derive(Default, Clone, Copy)]
pub struct IdHash(Quick);

impl std::hash::Hasher for IdHash {
    fn finish(&self) -> u64 {
        self.0 .0.rotate_left(26)
    }
    fn write(&mut self, bytes: &[u8]) {
        std::hash::Hasher::write(&mut self.0, bytes)
    }
    fn write_u8(&mut self, x: u8) {
        std::hash::Hasher::write_u8(&mut self.0, x)
    }
    fn write_u32(&mut self, x: u32) {
        std::hash::Hasher::write_u32(&mut self.0, x)
    }
    fn write_u64(&mut self, x: u64) {
        std::hash::Hasher::write_u64(&mut self.0, x)
    }
    fn write_usize(&mut self, x: usize) {
        std::hash::Hasher::write_usize(&mut self.0, x)
    }
}

/// A map hashed with [`IdHash`]: expressions' types by [`id`], names in scope.
pub type IdMap<K, V> = HashMap<K, V, std::hash::BuildHasherDefault<IdHash>>;
/// A set hashed with [`IdHash`].
pub type IdSet<K> = HashSet<K, std::hash::BuildHasherDefault<IdHash>>;

/// Values interned as small ids (tuples, shapes, …), each id the index of
/// its value, given out in the order the values are first asked for.
#[derive(Clone)]
struct Table<T> {
    items: Vec<T>,
    index: QuickMap<T, u32>,
}

impl<T: Clone + Eq + Hash> Table<T> {
    fn new() -> Self {
        Table { items: Vec::new(), index: QuickMap::default() }
    }

    fn find<Q: ?Sized + Hash + Eq>(&self, q: &Q) -> Option<u32>
    where
        T: Borrow<Q>,
    {
        self.index.get(q).copied()
    }

    fn push(&mut self, x: T) -> u32 {
        let i = self.items.len() as u32;
        self.index.insert(x.clone(), i);
        self.items.push(x);
        i
    }
}

/// A table shared by the whole compiler. While walks are tried on several
/// threads at once (see [`Infer::pass`]), each thread reads the table as it
/// was when they began and keeps what it would add in a table of its own
/// ([`Trial`]), under the ids they would have were they added to it next.
/// When a walk is taken in, in order, the values it added are added (or
/// found) in the order it added them, as a walk in one thread would add
/// them; where their ids are not the ones it gave them, its answer is
/// written with the tables' ([`Added::commit_mapped`]). So the ids are given
/// out in the order one thread gives them, whatever the number of threads.
type Shared<T> = LazyLock<RwLock<Arc<Table<T>>>>;

/// The tables as a trial walk sees them: the shared ones as they were, and
/// what it added.
struct Trial {
    tuples: (Arc<Table<Vec<Ty>>>, Table<Vec<Ty>>),
    shapes: (Arc<Table<(El, Vec<u32>)>>, Table<(El, Vec<u32>)>),
    syms: (Arc<Table<(usize, String)>>, Table<(usize, String)>),
    rows: (Arc<Table<Ty>>, Table<Ty>),
    instances: (Arc<Table<(usize, Vec<Ty>, Vec<u8>)>>, Table<(usize, Vec<Ty>, Vec<u8>)>),
    /// the walk added a value
    added: bool,
    /// the table of each value it added, in the order it added them (see
    /// [`TUPLE`] and the others)
    log: Vec<u8>,
}

/// The tables, as [`Trial::log`] names them.
const TUPLE: u8 = 0;
const SHAPE: u8 = 1;
const SYMBOL: u8 = 2;
const ROW: u8 = 3;
const INSTANCE: u8 = 4;

thread_local! {
    static TRIAL: std::cell::RefCell<Option<Trial>> = const { std::cell::RefCell::new(None) };
}

impl Trial {
    /// Trial walks on this thread until the guard goes, against the tables
    /// as they are.
    fn begin() -> TrialGuard {
        fn snap<T>(t: &Shared<T>) -> Arc<Table<T>> {
            t.read().unwrap().clone()
        }
        let trial = Trial {
            tuples: (snap(&TUPLES), Table::new()),
            shapes: (snap(&SHAPES), Table::new()),
            syms: (snap(&SYMS), Table::new()),
            rows: (snap(&ROWS), Table::new()),
            instances: (snap(&INSTANCES), Table::new()),
            added: false,
            log: Vec::new(),
        };
        TRIAL.with(|t| *t.borrow_mut() = Some(trial));
        TrialGuard
    }

    /// The next trial walk: nothing added yet.
    fn next() {
        TRIAL.with(|t| {
            if let Some(t) = t.borrow_mut().as_mut() {
                if t.added || !t.tuples.1.items.is_empty() || !t.shapes.1.items.is_empty() || !t.syms.1.items.is_empty() || !t.rows.1.items.is_empty() || !t.instances.1.items.is_empty() {
                    t.tuples.1 = Table::new();
                    t.shapes.1 = Table::new();
                    t.syms.1 = Table::new();
                    t.rows.1 = Table::new();
                    t.instances.1 = Table::new();
                }
                t.added = false;
                t.log.clear();
            }
        })
    }

    /// What the trial walk added (none when nothing).
    fn added() -> Option<Added> {
        TRIAL.with(|t| {
            let mut t = t.borrow_mut();
            let t = t.as_mut().filter(|t| t.added)?;
            fn own<T: Clone + Eq + Hash>(part: &mut (Arc<Table<T>>, Table<T>)) -> (usize, Vec<T>) {
                (part.0.items.len(), std::mem::replace(&mut part.1, Table::new()).items)
            }
            Some(Added { tuples: own(&mut t.tuples), shapes: own(&mut t.shapes), syms: own(&mut t.syms), rows: own(&mut t.rows), instances: own(&mut t.instances), log: std::mem::take(&mut t.log) })
        })
    }
}

/// The values a trial walk added to each table: the table's length when it
/// began (the id of the first), and the values in the order it asked.
struct Added {
    tuples: (usize, Vec<Vec<Ty>>),
    shapes: (usize, Vec<(El, Vec<u32>)>),
    syms: (usize, Vec<(usize, String)>),
    rows: (usize, Vec<Ty>),
    instances: (usize, Vec<(usize, Vec<Ty>, Vec<u8>)>),
    /// the table of each, in the order they were added
    log: Vec<u8>,
}

/// What the ids a trial walk gave the values it added are in the tables
/// (see [`Added::commit_mapped`]): an id from a table's length when the
/// walk began is the walk's own.
struct Remap {
    base: [u32; 5],
    map: [Vec<u32>; 5],
}

impl Remap {
    fn id(&self, table: u8, id: u32) -> u32 {
        let (base, map) = (self.base[table as usize], &self.map[table as usize]);
        if id >= base { map[(id - base) as usize] } else { id }
    }

    fn ty(&self, t: Ty) -> Ty {
        match t {
            Ty::Arr(e, n) => Ty::Arr(self.el(e), n),
            Ty::Obj(id) if id & INST != 0 => Ty::Obj(INST | self.id(INSTANCE, id & !INST)),
            Ty::Tup(id) => Ty::Tup(self.id(TUPLE, id)),
            Ty::Map(id) => Ty::Map(self.id(TUPLE, id)),
            Ty::Shaped(id) => Ty::Shaped(self.id(SHAPE, id)),
            t => t,
        }
    }

    fn el(&self, e: El) -> El {
        match e {
            El::Obj(id) if id & INST != 0 => El::Obj(INST | self.id(INSTANCE, id & !INST)),
            El::Tup(id) => El::Tup(self.id(TUPLE, id)),
            El::Rows(id) => El::Rows(self.id(ROW, id)),
            e => e,
        }
    }

    fn dim(&self, d: u32) -> u32 {
        if is_sym(d) { SYM | self.id(SYMBOL, d & !SYM) } else { d }
    }

    /// Whether every id the walk gave is the one the tables have.
    fn same(&self) -> bool {
        self.map.iter().zip(self.base).all(|(m, b)| m.iter().enumerate().all(|(i, &id)| id == b + i as u32))
    }

    /// A walk's answer and what it found, with the ids the tables have
    /// (left as they are when those are the walk's).
    fn apply(&self, out: &mut Spec, acc: &mut Acc) {
        if !self.same() {
            self.walk(out, acc);
        }
    }

    fn key(&self, k: &mut Key) {
        k.1.iter_mut().for_each(|t| *t = self.ty(*t));
    }

    /// A walk's answer and what it found, with the ids the tables have.
    fn walk(&self, out: &mut Spec, acc: &mut Acc) {
        let r = |t: &mut Ty| *t = self.ty(*t);
        out.params.iter_mut().for_each(r);
        r(&mut out.ret);
        out.exprs.values_mut().for_each(r);
        out.lets.values_mut().for_each(r);
        out.binds.values_mut().for_each(r);
        out.tuple_lets.values_mut().for_each(r);
        out.route_binds.values_mut().for_each(r);
        for (ps, t) in out.lambdas.values_mut() {
            ps.iter_mut().for_each(r);
            r(t);
        }
        out.calls.values_mut().for_each(|k| self.key(k));
        acc.found.iter_mut().for_each(|k| self.key(k));
        for rd in &mut acc.reading {
            match rd {
                Read::Known(_, t) => r(t),
                Read::New(k) => self.key(k),
            }
        }
    }
}

impl Added {
    /// The values added to the tables, in the order the walk added them,
    /// each written with the ids the tables have (those before it found or
    /// added already; each found or added under the table's lock, so
    /// another inference in the process interning at once changes only
    /// the ids); what the walk's ids are in the tables. (Where they are not
    /// the walk's, the walk in its turn is the walk as tried but for the
    /// ids, as a walk reads of a type's id only whether it is another's.)
    fn commit_mapped(self) -> Remap {
        fn put<T: Clone + Eq + Hash>(table: &Shared<T>, x: T) -> u32 {
            let mut w = table.write().unwrap();
            let t = Arc::make_mut(&mut w);
            match t.find(&x) {
                Some(i) => i,
                None => t.push(x),
            }
        }
        let base = [self.tuples.0, self.shapes.0, self.syms.0, self.rows.0, self.instances.0].map(|b| b as u32);
        let mut m = Remap { base, map: Default::default() };
        let (mut tuples, mut shapes, mut syms, mut rows, mut instances) =
            (self.tuples.1.into_iter(), self.shapes.1.into_iter(), self.syms.1.into_iter(), self.rows.1.into_iter(), self.instances.1.into_iter());
        for table in self.log {
            let id = match table {
                TUPLE => {
                    let x: Vec<Ty> = tuples.next().unwrap().into_iter().map(|t| m.ty(t)).collect();
                    put(&TUPLES, x)
                }
                SHAPE => {
                    let (el, dims) = shapes.next().unwrap();
                    put(&SHAPES, (m.el(el), dims.into_iter().map(|d| m.dim(d)).collect()))
                }
                SYMBOL => put(&SYMS, syms.next().unwrap()),
                ROW => {
                    let x = m.ty(rows.next().unwrap());
                    put(&ROWS, x)
                }
                _ => {
                    let (tid, args, lens) = instances.next().unwrap();
                    put(&INSTANCES, (tid, args.into_iter().map(|t| m.ty(t)).collect(), lens))
                }
            };
            m.map[table as usize].push(id);
        }
        m
    }
}

/// Trial walks end on this thread when it goes.
struct TrialGuard;

impl Drop for TrialGuard {
    fn drop(&mut self) {
        TRIAL.with(|t| *t.borrow_mut() = None);
    }
}

/// The id of `x` in `table` (added if new).
fn intern<T: Clone + Eq + Hash + Borrow<Q>, Q: ?Sized + Hash + Eq + ToOwned<Owned = T>>(
    table: &Shared<T>,
    part: fn(&mut Trial) -> &mut (Arc<Table<T>>, Table<T>),
    kind: u8,
    x: &Q,
) -> u32 {
    let tried = TRIAL.with(|t| {
        let mut t = t.borrow_mut();
        let trial = t.as_mut()?;
        let (snap, own) = part(trial);
        if let Some(i) = snap.find(x) {
            return Some(i);
        }
        let base = snap.items.len() as u32;
        if let Some(i) = own.find(x) {
            return Some(base + i);
        }
        let i = own.push(x.to_owned());
        trial.added = true;
        trial.log.push(kind);
        Some(base + i)
    });
    if let Some(i) = tried {
        return i;
    }
    if let Some(i) = table.read().unwrap().find(x) {
        return i;
    }
    let mut w = table.write().unwrap();
    let t = Arc::make_mut(&mut w);
    match t.find(x) {
        Some(i) => i,
        None => t.push(x.to_owned()),
    }
}

/// What `f` gives of the value of id `id` in `table`.
fn interned<T: Clone + Eq + Hash, R>(table: &Shared<T>, part: fn(&mut Trial) -> &mut (Arc<Table<T>>, Table<T>), id: u32, f: impl FnOnce(&T) -> R) -> R {
    let mut f = Some(f);
    let tried = TRIAL.with(|t| {
        let mut t = t.borrow_mut();
        let trial = t.as_mut()?;
        let (snap, own) = part(trial);
        let f = f.take().unwrap();
        let base = snap.items.len();
        Some(if id as usize >= base { f(&own.items[id as usize - base]) } else { f(&snap.items[id as usize]) })
    });
    match tried {
        Some(r) => r,
        None => (f.take().unwrap())(&table.read().unwrap().items[id as usize]),
    }
}

/// Tuple shapes, interned so a tuple type is a small copyable id.
static TUPLES: Shared<Vec<Ty>> = LazyLock::new(|| RwLock::new(Arc::new(Table::new())));

pub fn tuple_id(elems: &[Ty]) -> u32 {
    intern(&TUPLES, |t| &mut t.tuples, TUPLE, elems)
}

pub fn tuple_elems(id: u32) -> Vec<Ty> {
    interned(&TUPLES, |t| &mut t.tuples, id, |e| e.clone())
}

/// The map type of keys `k` and values `v`.
pub fn map_ty(k: Ty, v: Ty) -> Ty {
    Ty::Map(tuple_id(&[k, v]))
}

/// A list of `t` (a list of anything for a type not known yet).
fn list_of(t: Ty) -> Ty {
    match t {
        Ty::Never | Ty::Dyn => Ty::Arr(El::Dyn, 0),
        t => Ty::Arr(t.el(), 0),
    }
}

/// A map type's key and value types.
pub fn map_kv(id: u32) -> (Ty, Ty) {
    let t = tuple_elems(id);
    (t[0], t[1])
}

/// The element kinds and dimensions of arrays of rank 2 or more (`[f64 ×
/// _ × 3]`: f64, `[0, 3]`, 0 for a dimension not known), interned so
/// `Ty::Shaped` stays one small copyable id (and `Ty` no larger).
static SHAPES: Shared<(El, Vec<u32>)> = LazyLock::new(|| RwLock::new(Arc::new(Table::new())));

pub fn shape_id(el: El, dims: &[u32]) -> u32 {
    intern(&SHAPES, |t| &mut t.shapes, SHAPE, &(el, dims.to_vec()))
}

/// The elements' kind of an array of rank 2 or more.
pub fn shape_el(id: u32) -> El {
    interned(&SHAPES, |t| &mut t.shapes, id, |s| s.0)
}

/// The dimensions of an array of rank 2 or more (0: not known), a
/// dimension named in a function's parameters (`[f64 × n × k]`) as its
/// name's symbol (see [`dim_sym`]).
pub fn shape_dims(id: u32) -> Vec<u32> {
    interned(&SHAPES, |t| &mut t.shapes, id, |s| s.1.clone())
}

/// The dimensions known as numbers (0: not known, or only named): what
/// code generation may rely on.
pub fn known_dims(id: u32) -> Vec<u32> {
    shape_dims(id).into_iter().map(known).collect()
}

/// A dimension named in a function's parameters (`n` in `fn f(m: [f64 ×
/// n × n])`) whose size is not known when checking: a symbol standing for
/// it in the function's body, so the operations carry it (`⊠` of `[n × k]`
/// and `[k × m]` is `[n × m]`) and two different names do not mix. Held in
/// a dimension with this bit set, the rest the index of (function, name).
const SYM: u32 = 1 << 31;

static SYMS: Shared<(usize, String)> = LazyLock::new(|| RwLock::new(Arc::new(Table::new())));

/// The symbol of dimension name `n` of function `f`.
pub fn dim_sym(f: usize, n: &str) -> u32 {
    SYM | intern(&SYMS, |t| &mut t.syms, SYMBOL, &(f, n.to_string()))
}

/// Whether a dimension is a name's symbol.
pub fn is_sym(d: u32) -> bool {
    d & SYM != 0
}

/// The function and name of a symbol.
fn sym_of(d: u32) -> (usize, String) {
    interned(&SYMS, |t| &mut t.syms, d & !SYM, |s| s.clone())
}

/// A dimension's size when known as a number, else 0.
pub fn known(d: u32) -> u32 {
    if is_sym(d) { 0 } else { d }
}

/// A dimension as written: `3`, `_` or its name.
fn show_dim(d: u32) -> String {
    match d {
        0 => "_".into(),
        d if is_sym(d) => sym_of(d).1,
        d => d.to_string(),
    }
}

/// Whether two dimensions cannot be the same: two sizes that differ, or two
/// different names (a name and a number can: the name's size is not known).
fn dims_clash(x: u32, y: u32) -> bool {
    x != 0 && y != 0 && x != y && is_sym(x) == is_sym(y)
}

/// `t` with the names' symbols in its dimensions dropped (not known): the
/// type a function is specialised for (its own names are its own).
pub fn unnamed(t: Ty) -> Ty {
    match t {
        Ty::Shaped(id) if shape_dims(id).iter().any(|d| is_sym(*d)) => shaped_ty(shape_el(id), &known_dims(id)),
        t => t,
    }
}

/// `t` with the symbols of `f`'s names replaced by `binds` (a caller's
/// sizes or names for them; 0 where a name is not bound).
fn rename_dims(t: Ty, f: usize, binds: &[(String, u32)]) -> Ty {
    let Ty::Shaped(id) = t else { return t };
    let d = shape_dims(id);
    if !d.iter().any(|x| is_sym(*x)) {
        return t;
    }
    let e: Vec<u32> = d
        .iter()
        .map(|x| match is_sym(*x).then(|| sym_of(*x)) {
            Some((g, n)) if g == f => binds.iter().find(|(m, _)| *m == n).map(|(_, v)| *v).unwrap_or(0),
            _ => *x,
        })
        .collect();
    shaped_ty(shape_el(id), &e)
}

/// The array of rank 2 or more of `el` with these dimensions.
pub fn shaped_ty(el: El, dims: &[u32]) -> Ty {
    Ty::Shaped(shape_id(el, dims))
}

/// An array of `el` with these dimensions (0: not known): of rank 2 or
/// more a [`Ty::Shaped`], of rank 1 a list (its length kept when known
/// and short), of rank 0 a number.
pub fn shaped(el: El, dims: &[u32]) -> Ty {
    match dims {
        [] => Ty::of_el(el),
        [n] => Ty::Arr(el, fixed_len(el, known(*n) as usize)),
        _ => shaped_ty(el, dims),
    }
}

/// The elements an array of rank 2 or more holds: numbers and truth values.
pub fn shaped_el(el: El) -> bool {
    matches!(el, El::I64 | El::F64 | El::Bool)
}

/// The dimensions two arrays of the same rank have in common: each known
/// one where both agree (or one is not known), else not known.
fn join_dims(a: &[u32], b: &[u32]) -> Vec<u32> {
    a.iter().zip(b).map(|(x, y)| if x == y { *x } else if *x == 0 { *y } else if *y == 0 { *x } else { 0 }).collect()
}

/// Whether two arrays' dimensions can be the same: the same rank, and no
/// dimension known in both and different.
fn dims_fit(a: &[u32], b: &[u32]) -> bool {
    a.len() == b.len() && a.iter().zip(b).all(|(x, y)| !dims_clash(*x, *y))
}

/// `[f64 × _ × 3]` (the type as written).
fn show_shaped(el: &str, dims: &[u32]) -> String {
    let d: String = dims.iter().map(|n| format!(" × {}", show_dim(*n))).collect();
    format!("[{el}{d}]")
}

/// The row types of lists of lists (`[[i64]]`: rows `[i64]`), interned as
/// tuples are, so `El::Rows` stays a small copyable id.
static ROWS: Shared<Ty> = LazyLock::new(|| RwLock::new(Arc::new(Table::new())));

pub fn rows_id(row: Ty) -> u32 {
    intern(&ROWS, |t| &mut t.rows, ROW, &row)
}

pub fn rows_of(id: u32) -> Ty {
    interned(&ROWS, |t| &mut t.rows, id, |r| *r)
}

/// Generic instances (`Option[i64]`), interned so `Ty::Obj` stays a small
/// copyable id. A type without arguments is `Ty::Obj(type id)`; an instance is
/// `Ty::Obj(INST | index)`. Values are represented the same whatever the
/// arguments (fields are boxed handles), so instances only sharpen types.
///
/// A record instance can also carry a *shape*: the known length of each of
/// its list fields (`lens`, one per field, 0 = not known; see Ty::Arr), when
/// it was built from lists whose lengths the compiler knows. Reading such a
/// field gives a list of that length, so functions are specialised on it.
static INSTANCES: Shared<(usize, Vec<Ty>, Vec<u8>)> = LazyLock::new(|| RwLock::new(Arc::new(Table::new())));
const INST: u32 = 1 << 31;

/// The record/union type `tid` with type arguments `args` (`Never` = not known yet).
pub fn obj(tid: usize, args: &[Ty]) -> Ty {
    obj_shaped(tid, args, &[])
}

/// [`obj`] with the known lengths of the record's list fields.
pub fn obj_shaped(tid: usize, args: &[Ty], lens: &[u8]) -> Ty {
    let lens: &[u8] = if lens.iter().all(|n| *n == 0) { &[] } else { lens };
    if args.is_empty() && lens.is_empty() {
        return Ty::Obj(tid as u32);
    }
    Ty::Obj(INST | intern(&INSTANCES, |t| &mut t.instances, INSTANCE, &(tid, args.to_vec(), lens.to_vec())))
}

/// The declared type behind a `Ty::Obj` id.
pub fn obj_tid(id: u32) -> usize {
    if id & INST == 0 { id as usize } else { interned(&INSTANCES, |t| &mut t.instances, id & !INST, |i| i.0) }
}

/// The type arguments of a `Ty::Obj` id (empty for non-generic types).
pub fn obj_args(id: u32) -> Vec<Ty> {
    if id & INST == 0 { Vec::new() } else { interned(&INSTANCES, |t| &mut t.instances, id & !INST, |i| i.1.clone()) }
}

/// The known lengths of a record instance's list fields (empty: none known).
pub fn obj_lens(id: u32) -> Vec<u8> {
    if id & INST == 0 { Vec::new() } else { interned(&INSTANCES, |t| &mut t.instances, id & !INST, |i| i.2.clone()) }
}

/// Lengths both shapes agree on (0 where they differ).
fn join_lens(a: &[u8], b: &[u8]) -> Vec<u8> {
    if a.is_empty() || b.is_empty() {
        return Vec::new();
    }
    a.iter().zip(b).map(|(x, y)| if x == y { *x } else { 0 }).collect()
}

/// Type-parameter bindings of an instance: `T → i64`. Unknown arguments are dynamic.
pub fn inst_env(p: &Program, id: u32) -> Vec<(String, Ty)> {
    let td = &p.types[obj_tid(id)];
    let args = obj_args(id);
    td.decl
        .params
        .iter()
        .enumerate()
        .map(|(i, n)| (n.clone(), args.get(i).copied().filter(|t| *t != Ty::Never).unwrap_or(Ty::Dyn)))
        .collect()
}

/// Type of a field declared as `ft` in a value of type `of` (an instance or `Dyn`).
pub fn field_type(p: &Program, tid: usize, of: Ty, ft: &Type) -> Ty {
    let env = match of {
        Ty::Obj(id) if obj_tid(id) == tid => inst_env(p, id),
        _ => p.types[tid].decl.params.iter().map(|n| (n.clone(), Ty::Dyn)).collect(),
    };
    let t = ann_env(p, p.types[tid].module, ft, &env).unwrap_or(Ty::Dyn);
    // a list field of a shaped record: its known length
    if let (Ty::Obj(id), Ty::Arr(el, 0)) = (of, t)
        && let TypeKind::Record(fs) = &p.types[tid].decl.kind
        && let Some(i) = fs.iter().position(|(_, f, _)| std::ptr::eq(f, ft))
    {
        let lens = obj_lens(id);
        if let Some(n) = lens.get(i).copied().filter(|n| *n > 0) {
            return Ty::Arr(el, fixed_len(el, n as usize));
        }
    }
    t
}

/// Can a value of type `b` stand where `a` is expected (and vice versa)?
/// Unknown parts (`Dyn`, `Never`) are compatible with anything.
pub fn compatible(a: Ty, b: Ty) -> bool {
    match (a, b) {
        _ if a == b => true,
        (Ty::Dyn | Ty::Never, _) | (_, Ty::Dyn | Ty::Never) => true,
        (Ty::Obj(x), Ty::Obj(y)) => {
            obj_tid(x) == obj_tid(y) && {
                let (p, q) = (obj_args(x), obj_args(y));
                p.is_empty() || q.is_empty() || p.iter().zip(&q).all(|(s, t)| compatible(*s, *t))
            }
        }
        (Ty::Arr(x, _), Ty::Arr(y, _)) => x == El::Dyn || y == El::Dyn || compatible(Ty::of_el(x), Ty::of_el(y)),
        (Ty::Shaped(a), Ty::Shaped(b)) => shape_el(a) == shape_el(b) && dims_fit(&shape_dims(a), &shape_dims(b)),
        (Ty::Tup(x), Ty::Tup(y)) => {
            let (p, q) = (tuple_elems(x), tuple_elems(y));
            p.len() == q.len() && p.iter().zip(&q).all(|(s, t)| compatible(*s, *t))
        }
        _ => false,
    }
}

/// The more precise of two compatible types (`Option[i64]` over `Option[?]`).
pub fn refine(a: Ty, got: Ty) -> Ty {
    match (a, got) {
        (Ty::Dyn | Ty::Never, g) => g,
        (Ty::Obj(x), Ty::Obj(y)) if obj_tid(x) == obj_tid(y) => {
            let (p, q) = (obj_args(x), obj_args(y));
            // a value's shape is more precise than a declaration's
            let lens = if obj_lens(y).is_empty() { obj_lens(x) } else { obj_lens(y) };
            if p.is_empty() || q.is_empty() || p.len() != q.len() {
                return obj_shaped(obj_tid(x), &p, &lens);
            }
            let r: Vec<Ty> = p.iter().zip(&q).map(|(s, t)| refine(*s, *t)).collect();
            obj_shaped(obj_tid(x), &r, &lens)
        }
        (Ty::Arr(El::Dyn, _), g @ Ty::Arr(_, _)) => g,
        (Ty::Shaped(a), Ty::Shaped(b)) => shaped_ty(shape_el(a), &join_dims(&shape_dims(a), &shape_dims(b))),
        _ => a,
    }
}

/// Whether `t` holds a list of numbers anywhere: itself, rows of them, a
/// tuple's part or a generic record's (`Option[[u8]]`).
fn holds_num_list(t: Ty) -> bool {
    match t {
        Ty::Arr(El::I64 | El::F64 | El::Bool | El::U8 | El::I32 | El::F32 | El::Int(_), _) => true,
        Ty::Arr(El::Rows(r), _) => holds_num_list(rows_of(r)),
        Ty::Tup(id) => tuple_elems(id).into_iter().any(holds_num_list),
        Ty::Obj(id) => obj_args(id).into_iter().any(holds_num_list),
        _ => false,
    }
}

/// A function's result type: its declared type `d` where the body gives
/// that (`g`), and the body's own type at each list of numbers inside it
/// (rows, a tuple's part, an `Option`'s value) that the body does not give
/// as such. The code generator converts a whole list returned (`-> [u8]`
/// of other whole numbers, `-> [i64]` of a list of unknown type), not one
/// inside another value, so a declaration taken there unconverted made a
/// list of one kind typed as another: `-> ([u8], i64)` returning
/// `(concat(be(n), bs), 2)`, whose `[i64]` part was then read as bytes and
/// stopped the program. A list of numbers is always of the kind its type
/// says, which typed reads rely on.
pub fn ret_kinds(d: Ty, g: Ty) -> Ty {
    match d {
        // (a whole list of numbers: as before, converted where returned)
        Ty::Arr(El::I64 | El::F64 | El::Bool | El::U8 | El::I32 | El::F32 | El::Int(_), _) => d,
        _ => inner_kinds(d, g),
    }
}

fn inner_kinds(d: Ty, g: Ty) -> Ty {
    if d == g || g == Ty::Never || !holds_num_list(d) {
        return d;
    }
    match (d, g) {
        (Ty::Tup(a), Ty::Tup(b)) => {
            let (x, y) = (tuple_elems(a), tuple_elems(b));
            if x.len() != y.len() {
                return g;
            }
            let r: Vec<Ty> = x.iter().zip(&y).map(|(p, q)| inner_kinds(*p, *q)).collect();
            Ty::Tup(tuple_id(&r))
        }
        (Ty::Obj(a), Ty::Obj(b)) if obj_tid(a) == obj_tid(b) => {
            let (x, y) = (obj_args(a), obj_args(b));
            if x.len() != y.len() {
                return d;
            }
            let r: Vec<Ty> = x.iter().zip(&y).map(|(p, q)| inner_kinds(*p, *q)).collect();
            obj_shaped(obj_tid(a), &r, &obj_lens(a))
        }
        (Ty::Arr(El::Rows(r1), _), Ty::Arr(El::Rows(r2), _)) if inner_kinds(rows_of(r1), rows_of(r2)) == rows_of(r1) => d,
        (Ty::Arr(e1, _), Ty::Arr(e2, _)) if e1 == e2 => d,
        _ => g,
    }
}

/// Bind type parameters by matching annotation `t` against an actual type.
/// A parameter seen with two different concrete types reports a conflict.
pub fn unify(p: &Program, module: ModId, t: &Type, got: Ty, params: &[String], env: &mut Vec<(String, Ty)>, conflict: &mut Option<String>) {
    if got == Ty::Never {
        return;
    }
    match t {
        Type::Named(n, _) if params.contains(n) => match env.iter_mut().find(|(m, _)| m == n) {
            Some((_, b)) => {
                if compatible(*b, got) {
                    *b = refine(*b, got);
                } else if conflict.is_none() {
                    *conflict = Some(format!("type parameter `{n}` is {} in one place and {} in another", show(p, *b), show(p, got)));
                }
            }
            None => env.push((n.clone(), got)),
        },
        Type::Tuple(ts, _) => {
            if let Ty::Tup(id) = got {
                for (t, g) in ts.iter().zip(tuple_elems(id)) {
                    unify(p, module, t, g, params, env, conflict);
                }
            }
        }
        Type::Array(inner, _) | Type::Sized(inner, _, _) => {
            if let Ty::Arr(el, _) = got
                && el != El::Dyn
            {
                unify(p, module, inner, Ty::of_el(el), params, env, conflict);
            }
        }
        Type::App(n, targs, _) => {
            if let (Some(Resolved::Type(tid)), Ty::Obj(id)) = (p.lookup(module, &type_path(n)), got)
                && obj_tid(id) == tid
            {
                for (ta, ga) in targs.iter().zip(obj_args(id)) {
                    unify(p, module, ta, ga, params, env, conflict);
                }
            }
        }
        _ => {}
    }
}

/// Element type of an array.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum El {
    I64,
    F64,
    Bool,
    Char,
    /// strings (a list of strings)
    Str,
    /// records / unions (a list of records)
    Obj(u32),
    /// bytes (`[u8]`): stored one per byte; each element reads as an i64
    U8,
    /// tuples (a list of tuples)
    Tup(u32),
    /// lists of a known type (a list of lists, `[[i64]]`: each element one
    /// row, the row's type interned, see [`rows_of`])
    Rows(u32),
    Dyn,
    /// 32-bit floats and integers (`[f32]`, `[i32]`): 4 bytes each; f32
    /// arithmetic rounds to f32, i32 arithmetic wraps
    F32,
    I32,
    /// complex numbers (`[c64]`, `[c128]`): two f32 (two f64) each, flat
    C64,
    C128,
    /// the other sized integers (`[i8]`, `[i16]`, `[u16]`, `[u32]`, `[u64]`):
    /// stored at their width; arithmetic on them wraps, as on i32
    /// (`[i32]` is [`El::I32`] and `[u8]` is [`El::U8`]: see [`El::int`])
    Int(Ik),
}

/// A whole-number type other than i64: i8, i16, i32, u8, u16, u32, u64.
/// Each is stored at its width and its arithmetic wraps at it (two's
/// complement), as C's unsigned arithmetic and Rust's `wrapping_*` do; a
/// value of a wider type given where one is declared is converted, and one
/// it cannot hold stops the program (a constant: an error when checking).
/// (u8 is the byte: an element of a `[u8]` reads as an i64, 0 … 255, as
/// before; a `u8` of its own wraps as the others do.)
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Ik {
    /// its width in bits: 1 … 64 (signed: 1 … 63; i64 is [`Ty::I64`])
    w: u8,
    signed: bool,
}

/// The names of the whole-number types of every width: `u1` … `u64`,
/// `i1` … `i64` (`i64` itself is [`Ty::I64`], not an [`Ik`]).
static NAMES: std::sync::LazyLock<Vec<String>> = std::sync::LazyLock::new(|| (1..=64).flat_map(|w| [format!("u{w}"), format!("i{w}")]).collect());

/// Sized whole numbers of a width other than 8, 16, 32 or 64 bits (`u4`,
/// `i12`): stored in the next of those widths and computed on there, and
/// checked against their own range where a value is given to one (a `let`,
/// a parameter, a field, a result).
impl Ik {
    pub const I8: Ik = Ik { w: 8, signed: true };
    pub const I16: Ik = Ik { w: 16, signed: true };
    pub const I32: Ik = Ik { w: 32, signed: true };
    pub const U8: Ik = Ik { w: 8, signed: false };
    pub const U16: Ik = Ik { w: 16, signed: false };
    pub const U32: Ik = Ik { w: 32, signed: false };
    pub const U64: Ik = Ik { w: 64, signed: false };
    pub const ALL: [Ik; 7] = [Ik::I8, Ik::I16, Ik::I32, Ik::U8, Ik::U16, Ik::U32, Ik::U64];
    /// A whole-number type of `w` bits (unsigned: 1 … 64; signed: 1 … 63).
    pub fn of_width(w: u32, signed: bool) -> Option<Ik> {
        (w >= 1 && w <= if signed { 63 } else { 64 }).then_some(Ik { w: w as u8, signed })
    }
    /// The bits it is stored and computed in: 8, 16, 32 or 64.
    pub fn bits(self) -> u32 {
        match self.w {
            ..=8 => 8,
            9..=16 => 16,
            17..=32 => 32,
            _ => 64,
        }
    }
    /// Its own width: `u4`'s 4 (`bits` is 8).
    pub fn width(self) -> u32 {
        self.w as u32
    }
    /// The type it is stored as (`u4`: `u8`; `i12`: `i16`; `i40`: none,
    /// an i64, see [`Ik::storage_ty`]).
    pub fn storage(self) -> Ik {
        Ik { w: self.bits() as u8, signed: self.signed }
    }
    /// The type its values are computed as: the type it is stored as (an
    /// i64 for a signed type wider than 32 bits).
    pub fn storage_ty(self) -> Ty {
        if self.signed && self.bits() == 64 { Ty::I64 } else { Ty::int(self.storage()) }
    }
    /// Whether it is stored at its own width (8, 16, 32 or 64 bits).
    pub fn exact(self) -> bool {
        self.w as u32 == self.bits()
    }
    pub fn signed(self) -> bool {
        self.signed
    }
    pub fn name(self) -> &'static str {
        &NAMES[2 * (self.w as usize - 1) + usize::from(self.signed)]
    }
    pub fn of_name(n: &str) -> Option<Ik> {
        let signed = match n.as_bytes().first()? {
            b'u' => false,
            b'i' => true,
            _ => return None,
        };
        let d = &n[1..];
        if d.is_empty() || d.starts_with('0') || !d.bytes().all(|c| c.is_ascii_digit()) {
            return None;
        }
        Ik::of_width(d.parse().ok()?, signed)
    }
    /// The runtime's dtype (`MIM_I8` … in mimic_rt.c), of the type it is
    /// stored as.
    pub fn dtype(self) -> i32 {
        match (self.bits(), self.signed) {
            (8, true) => 13,
            (16, true) => 14,
            (32, true) => 10,
            (64, true) => 0,
            (8, false) => 8,
            (16, false) => 15,
            (32, false) => 16,
            _ => 17,
        }
    }
    /// The C type it is (`uint16_t`, …).
    pub fn c_name(self) -> &'static str {
        match (self.bits(), self.signed) {
            (8, true) => "int8_t",
            (16, true) => "int16_t",
            (32, true) => "int32_t",
            (64, true) => "int64_t",
            (8, false) => "uint8_t",
            (16, false) => "uint16_t",
            (32, false) => "uint32_t",
            _ => "uint64_t",
        }
    }
    /// `v` wrapped into the type it is stored as (as an i64; a u64 as its
    /// bit pattern).
    pub fn wrap(self, v: i64) -> i64 {
        match (self.bits(), self.signed) {
            (8, true) => v as i8 as i64,
            (16, true) => v as i16 as i64,
            (32, true) => v as i32 as i64,
            (8, false) => v as u8 as i64,
            (16, false) => v as u16 as i64,
            (32, false) => v as u32 as i64,
            _ => v,
        }
    }
    /// Whether the number `v` is a value of this type (a u64: any of 0 or more).
    pub fn fits(self, v: i64) -> bool {
        if self == Ik::U64 {
            return v >= 0;
        }
        let (lo, hi) = self.range();
        lo <= v && v <= hi
    }
    /// Whether every value of `o` is one of this type.
    pub fn holds(self, o: Ik) -> bool {
        match (self.signed(), o.signed()) {
            (false, true) => false,
            (true, false) => self.width() > o.width(),
            _ => self.width() >= o.width(),
        }
    }
    /// The smallest and largest values (a u64's largest: i64::MAX, the
    /// largest an i64 shows; see [`Ik::fits`]).
    pub fn range(self) -> (i64, i64) {
        if self.w == 64 {
            return (0, i64::MAX);
        }
        if self.signed() { (-(1i64 << (self.w - 1)), (1i64 << (self.w - 1)) - 1) } else { (0, (1i64 << self.w) - 1) }
    }
}

/// Two different sized integer types together (neither a u8, which joins
/// the other): the one holding the other's values, else the smallest
/// signed type holding both (u16 and i16: i32; u32 and i32: i64), and u64
/// with a signed type u64, as in C. (As the runtime's `join_ints`.)
pub fn join_ints(a: Ik, b: Ik) -> Ty {
    if a.holds(b) {
        return Ty::int(a);
    }
    if b.holds(a) {
        return Ty::int(b);
    }
    let u = if a.signed() { b } else { a };
    match u.bits() {
        8 => Ty::int(Ik::I16),
        16 => Ty::int(Ik::I32),
        32 => Ty::I64,
        _ => Ty::int(Ik::U64),
    }
}

impl El {
    /// The element kind of a list of `k` (`[i32]` and `[u8]` have their own).
    pub fn int(k: Ik) -> El {
        match k {
            Ik::I32 => El::I32,
            Ik::U8 => El::U8,
            k => El::Int(k),
        }
    }
    /// The whole-number type a list of this kind stores (i32 and the sized
    /// ones, bytes too); None for i64 and anything else.
    pub fn int_k(self) -> Option<Ik> {
        match self {
            El::I32 => Some(Ik::I32),
            El::U8 => Some(Ik::U8),
            El::Int(k) => Some(k),
            _ => None,
        }
    }
}

/// The longest list whose length types carry (see [`Ty::Arr`]): 16, so a
/// 3×3 kernel (9) or a 4×4 matrix stays in registers.
pub const MAX_FIXED: usize = 16;

thread_local! {
    /// While [`infer`] runs: lengths of any size are carried (see [`fixed_len`]).
    static LONG: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// The code generator's byte slots (see [`ByteSlots`]), for its own
    /// second inference only.
    static BYTE_SLOTS: std::cell::RefCell<Option<Arc<ByteSlots>>> = const { std::cell::RefCell::new(None) };
    /// The declared types (by address, in the program's type declarations)
    /// of the record fields the code generator stores as bytes: while it
    /// compiles a program (see [`set_byte_fields`]).
    static BYTE_FIELDS: std::cell::RefCell<Arc<HashSet<usize>>> = std::cell::RefCell::new(Arc::new(HashSet::new()));
}

/// The record fields of `fields` (type, position) read as `[u8]` wherever
/// their declared type is resolved ([`ann_env`]), until set again: by the
/// code generator, for its second inference and for the code it makes
/// after it. An empty set turns it off.
pub fn set_byte_fields(p: &Program, fields: &HashSet<(u32, usize)>) {
    let addrs: HashSet<usize> = fields
        .iter()
        .filter_map(|(t, k)| match &p.types.get(*t as usize)?.decl.kind {
            TypeKind::Record(fs) => fs.get(*k).map(|(_, ft, _)| ft as *const Type as usize),
            TypeKind::Union(_) => None,
        })
        .collect();
    BYTE_FIELDS.with(|b| *b.borrow_mut() = Arc::new(addrs));
}

/// Lists of whole numbers the code generator proved to hold bytes only
/// (0 … 255, for every value made or handed there), which it stores as
/// bytes: typed `[u8]` in its own second inference as if the program had
/// declared them so. An element of a `[u8]` is an i64 with i64 arithmetic,
/// as one of an `[i64]` is, so the program means the same; only the code
/// generator sees these types (checking, messages and editors run the
/// first inference only).
#[derive(Default, Clone, Debug)]
pub struct ByteSlots {
    /// `let`s of a list, by statement id
    pub lets: HashSet<usize>,
    /// a function's list parameter (function, position)
    pub params: HashSet<(FnId, usize)>,
    /// a function's list result
    pub rets: HashSet<FnId>,
    /// a list part of a function's tuple result (function, position)
    pub ret_parts: HashSet<(FnId, usize)>,
    /// a list field of a record type (type, position)
    pub fields: HashSet<(u32, usize)>,
    /// `concat`s and `push`es (by expression) of whole numbers proven to
    /// give bytes only: one of bytes and one of i64 gives bytes (each
    /// number narrowed where it is copied), not a list of i64
    pub concats: HashSet<usize>,
    /// lists of whole numbers written out (by expression) that are all a
    /// byte slot is handed where they cross into it: made as bytes
    pub literals: HashSet<usize>,
    /// indexed assignments (by statement) whose value was proven a byte
    /// (or a list of bytes): taken by a list of bytes as they are
    pub stores: HashSet<usize>,
    /// `let`s (by statement) typed a list of i64 before any slot: one the
    /// slots' bytes reach (`let mut m = xs`, `xs` a slot) stays a list of
    /// i64 when an indexed assignment writes into it what is not proven a
    /// byte, as the program meant; a list the program itself made bytes
    /// keeps them, and stops at a number that is not one
    pub wide: HashSet<usize>,
}

impl ByteSlots {
    pub fn is_empty(&self) -> bool {
        self.lets.is_empty() && self.params.is_empty() && self.rets.is_empty() && self.ret_parts.is_empty() && self.fields.is_empty()
    }
}

/// [`infer`] with the code generator's byte slots taken as declared `[u8]`.
pub fn infer_with_bytes(p: &Program, roots: &[Key], slots: ByteSlots) -> TypeInfo {
    let before = BYTE_FIELDS.with(|b| b.borrow().clone());
    set_byte_fields(p, &slots.fields);
    BYTE_SLOTS.with(|b| *b.borrow_mut() = Some(Arc::new(slots)));
    let r = infer(p, roots);
    BYTE_SLOTS.with(|b| *b.borrow_mut() = None);
    BYTE_FIELDS.with(|b| *b.borrow_mut() = before);
    r
}

/// A number written from 0 to 255, or one masked to a byte (`x & 255`,
/// `(v >>> 8) & 0xFF`): a byte whatever `x` is.
fn byte_valued(e: &Expr) -> bool {
    let small = |x: &Expr| matches!(x.kind, ExprKind::Int(v) if (0..=255).contains(&v));
    match &e.kind {
        ExprKind::Int(_) => small(e),
        ExprKind::Binary { op: BinOp::BitAnd, lhs, rhs } => small(lhs) || small(rhs),
        _ => false,
    }
}

/// Whether the `let` `key` was a list of i64 before the second inference's
/// slots (see [`ByteSlots::wide`]): bytes they give it may widen back.
fn slot_widened(key: usize) -> bool {
    BYTE_SLOTS.with(|b| b.borrow().as_ref().is_some_and(|sl| sl.wide.contains(&key)))
}

/// Whether the second inference's slots made the `let` `key` (a list of
/// i64 before them) a list of bytes that the indexed assignment `s` of
/// `value` writes what is not proven a byte into: it stays a list of i64.
fn slot_store_widens(key: usize, s: &Stmt, value: &Expr, v: Ty) -> bool {
    BYTE_SLOTS.with(|b| match b.borrow().as_ref() {
        Some(sl) => sl.wide.contains(&key) && !sl.stores.contains(&id(s)) && !matches!(v, Ty::Arr(El::U8, _) | Ty::Int(Ik::U8) | Ty::Bool | Ty::Never) && !byte_valued(value),
        None => false,
    })
}

/// `t` as bytes when the slot `pick` names is a byte slot and `t` a list of
/// whole numbers.
fn as_byte_slot(t: Ty, pick: impl FnOnce(&ByteSlots) -> bool) -> Ty {
    if !matches!(t, Ty::Arr(El::I64, _)) {
        return t;
    }
    BYTE_SLOTS.with(|b| match b.borrow().as_ref() {
        Some(s) if pick(s) => Ty::Arr(El::U8, 0),
        _ => t,
    })
}

/// The known length of a list of `el` with `n` elements: lists of numbers
/// and truth values of 1..=MAX_FIXED elements; else 0 (not known).
///
/// While types are inferred, a longer list's length is carried too (a
/// sized list `[i64 × 81]`, `⍳ 81`, what `¨` and elementwise operations
/// make of them), so a list of another length bound to one, passed for
/// one or returned as one is an error when checking, as for a short one.
/// Those lengths stay inside a function: a call's arguments and the types
/// the compiler is handed have them dropped ([`regs_only`]), so a list
/// longer than 16 is never taken as one kept in registers.
/// Elements a swizzle picks: numbers and truth values.
pub fn numeric_el(el: El) -> bool {
    matches!(el, El::I64 | El::F64 | El::Bool | El::F32 | El::I32 | El::U8 | El::Int(_) | El::C64 | El::C128)
}

pub fn fixed_len(el: El, n: usize) -> u32 {
    let most = if LONG.with(|l| l.get()) { u32::MAX as usize } else { MAX_FIXED };
    if reg_el(el) && (1..=most).contains(&n) { n as u32 } else { 0 }
}

/// The elements of a list whose length the compiler keeps (and which, of
/// 1 … [`MAX_FIXED`] elements, lives in registers): numbers of every kind
/// but complex ones, and truth values.
pub fn reg_el(el: El) -> bool {
    matches!(el, El::I64 | El::F64 | El::Bool | El::F32 | El::I32 | El::U8 | El::Int(_))
}

/// `t` with the lengths of lists longer than [`MAX_FIXED`] dropped (in
/// tuples, rows and type arguments too): the lengths the compiler keeps.
pub fn regs_only(t: Ty) -> Ty {
    match t {
        Ty::Arr(El::Rows(r), n) => Ty::Arr(El::Rows(rows_id(regs_only(rows_of(r)))), if n as usize > MAX_FIXED { 0 } else { n }),
        Ty::Arr(el, n) if n as usize > MAX_FIXED => Ty::Arr(el, 0),
        Ty::Tup(id) => Ty::Tup(tuple_id(&tuple_elems(id).into_iter().map(regs_only).collect::<Vec<_>>())),
        Ty::Map(id) => {
            let (k, v) = map_kv(id);
            map_ty(regs_only(k), regs_only(v))
        }
        Ty::Obj(id) if id & INST != 0 => obj_shaped(obj_tid(id), &obj_args(id).into_iter().map(regs_only).collect::<Vec<_>>(), &obj_lens(id)),
        _ => t,
    }
}

/// A record field's known length: declared as a list of numbers, given a
/// list of known length (its elements are converted to the declared type).
/// (At most [`MAX_FIXED`]: a record's shape is kept in registers.)
fn shape_len(declared: Ty, given: Option<Ty>) -> u8 {
    match (declared, given) {
        (Ty::Arr(el, 0), Some(Ty::Arr(g, n))) if reg_el(el) && n > 0 && n as usize <= MAX_FIXED && reg_el(g) => {
            fixed_len(el, n as usize) as u8
        }
        _ => 0,
    }
}

/// `t` with no list lengths in it: `[i64 × 3]` is `[i64]`, in tuples, rows
/// and type arguments too (a record's shape is dropped).
pub fn no_lens(t: Ty) -> Ty {
    match t {
        Ty::Arr(El::Rows(r), _) => Ty::Arr(El::Rows(rows_id(no_lens(rows_of(r)))), 0),
        Ty::Arr(el, _) => Ty::Arr(el, 0),
        Ty::Tup(id) => Ty::Tup(tuple_id(&tuple_elems(id).into_iter().map(no_lens).collect::<Vec<_>>())),
        Ty::Obj(id) if id & INST != 0 => obj(obj_tid(id), &obj_args(id).into_iter().map(no_lens).collect::<Vec<_>>()),
        _ => t,
    }
}

/// The length an elementwise operation on `a` and `b` gives, when known.
fn same_len(a: Ty, b: Ty) -> u32 {
    match (a, b) {
        (Ty::Arr(_, n), Ty::Arr(_, m)) => if n == m { n } else { 0 },
        (Ty::Arr(_, n), _) | (_, Ty::Arr(_, n)) => n,
        _ => 0,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
pub enum Ty {
    /// No information yet (fixpoint bottom) / does not return.
    #[default]
    Never,
    Unit,
    I64,
    F64,
    Bool,
    Char,
    /// Array (vectors); `Arr(El::Char, 0)` is a string. The second field is
    /// the length when it is known and small (1..=MAX_FIXED): a list of
    /// numbers whose length the compiler knows (a literal, `⍳ 5`, and what
    /// elementwise operations and `¨` make of them); 0 when it is not known.
    /// Functions are specialised on it like on any other type, so code for a
    /// list of 5 numbers can keep them in registers. (While types are
    /// inferred, inside a function, any length: see [`fixed_len`].)
    Arr(El, u32),
    /// A record or union value of a user-declared type.
    Obj(u32),
    /// A tuple (interned element types, see [`tuple_elems`]).
    Tup(u32),
    /// A map with its key and value types (`[str: i64]`; the two interned
    /// as a tuple, see [`map_kv`]). Held as a pointer, as `Dyn` is.
    Map(u32),
    /// Unknown statically: a boxed runtime value.
    Dyn,
    /// An array of rank 2 or more (a matrix made by `⥊`; `[f64 × _ × _]`):
    /// its elements' kind and its dimensions, interned (see [`shape_el`]
    /// and [`shape_dims`]; 0 for a dimension not known). Held as the runtime holds it:
    /// a list of its elements in row-major order whose header points to
    /// its dimensions.
    Shaped(u32),
    /// 32-bit float and integer scalars (for now boxed: their arithmetic is
    /// the runtime's)
    F32,
    I32,
    /// complex numbers: two f32 (`c64`) or two f64 (`c128`), the real part
    /// first; kept in registers as a pair of floats
    C64,
    C128,
    /// The other sized integers: i8, i16, u8, u16, u32, u64 (see [`Ik`];
    /// i32 is [`Ty::I32`], see [`Ty::int`]).
    Int(Ik),
}

impl Ty {
    pub fn is_scalar(self) -> bool {
        matches!(self, Ty::I64 | Ty::F64 | Ty::Bool | Ty::Char | Ty::F32 | Ty::I32 | Ty::C64 | Ty::C128 | Ty::Int(_))
    }
    /// The type of a value of `k` (i32 has its own).
    pub fn int(k: Ik) -> Ty {
        if k == Ik::I32 { Ty::I32 } else { Ty::Int(k) }
    }
    /// The sized whole-number type this is (i32 and the others; not i64).
    pub fn int_k(self) -> Option<Ik> {
        match self {
            Ty::I32 => Some(Ik::I32),
            Ty::Int(k) => Some(k),
            _ => None,
        }
    }
    /// A whole number of any width (i64, i32, the sized ones).
    pub fn is_int(self) -> bool {
        self == Ty::I64 || self.int_k().is_some()
    }
    /// c64 or c128
    pub fn is_complex(self) -> bool {
        matches!(self, Ty::C64 | Ty::C128)
    }
    /// f64 or f32
    pub fn is_float(self) -> bool {
        matches!(self, Ty::F64 | Ty::F32)
    }
    /// Scalars that live unboxed in registers.
    pub fn is_unboxed(self) -> bool {
        matches!(self, Ty::I64 | Ty::F64 | Ty::Bool)
    }
    pub fn el(self) -> El {
        match self {
            Ty::I64 => El::I64,
            Ty::F64 => El::F64,
            Ty::Bool => El::Bool,
            Ty::Char => El::Char,
            Ty::F32 => El::F32,
            Ty::I32 => El::I32,
            Ty::Int(k) => El::int(k),
            Ty::C64 => El::C64,
            Ty::C128 => El::C128,
            Ty::Arr(El::Char, _) => El::Str,
            Ty::Obj(t) => El::Obj(t),
            Ty::Tup(t) => El::Tup(t),
            // (a list of known element type: rows of unknown type, and text,
            // stay as they were)
            Ty::Arr(e, _) if !matches!(e, El::Char | El::Dyn) => El::Rows(rows_id(Ty::Arr(e, 0))),
            _ => El::Dyn,
        }
    }
    pub fn of_el(e: El) -> Ty {
        match e {
            El::I64 => Ty::I64,
            El::F64 => Ty::F64,
            El::Bool => Ty::Bool,
            El::Char => Ty::Char,
            El::Str => Ty::Arr(El::Char, 0),
            El::Obj(t) => Ty::Obj(t),
            El::U8 => Ty::I64,
            El::Tup(t) => Ty::Tup(t),
            El::Rows(r) => rows_of(r),
            El::Dyn => Ty::Dyn,
            El::F32 => Ty::F32,
            El::I32 => Ty::I32,
            El::C64 => Ty::C64,
            El::C128 => Ty::C128,
            El::Int(k) => Ty::Int(k),
        }
    }
    pub fn join(self, o: Ty) -> Ty {
        match (self, o) {
            (Ty::Never, x) | (x, Ty::Never) => x,
            (a, b) if a == b => a,
            (Ty::Arr(x, _), Ty::Arr(y, _)) if x == y => Ty::Arr(x, 0), // lengths differ
            (Ty::Arr(_, _), Ty::Arr(_, _)) => Ty::Arr(El::Dyn, 0),
            // (arrays of one kind and rank: the dimensions both have)
            (Ty::Shaped(a), Ty::Shaped(b)) if shape_el(a) == shape_el(b) && shape_dims(a).len() == shape_dims(b).len() => shaped_ty(shape_el(a), &join_dims(&shape_dims(a), &shape_dims(b))),
            (Ty::Obj(a), Ty::Obj(b)) if obj_tid(a) == obj_tid(b) => {
                let (x, y) = (obj_args(a), obj_args(b));
                let lens = join_lens(&obj_lens(a), &obj_lens(b));
                if x.len() != y.len() {
                    return obj_shaped(obj_tid(a), &[], &lens);
                }
                let j: Vec<Ty> = x.iter().zip(&y).map(|(p, q)| p.join(*q)).collect();
                obj_shaped(obj_tid(a), &j, &lens)
            }
            (Ty::Map(a), Ty::Map(b)) => {
                let ((k1, v1), (k2, v2)) = (map_kv(a), map_kv(b));
                map_ty(k1.join(k2), v1.join(v2))
            }
            (Ty::Tup(a), Ty::Tup(b)) => {
                let (x, y) = (tuple_elems(a), tuple_elems(b));
                if x.len() != y.len() {
                    return Ty::Dyn;
                }
                let j: Vec<Ty> = x.iter().zip(&y).map(|(p, q)| p.join(*q)).collect();
                Ty::Tup(tuple_id(&j))
            }
            _ => Ty::Dyn,
        }
    }
}

impl std::fmt::Display for Ty {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let el = |e: &El| match e {
            El::I64 => "i64",
            El::F64 => "f64",
            El::Bool => "bool",
            El::Char => "char",
            El::Str => "str",
            El::Obj(_) => "record",
            El::U8 => "u8",
            El::Tup(_) => "tuple",
            El::Rows(_) => "list",
            El::Dyn => "?",
            El::F32 => "f32",
            El::I32 => "i32",
            El::C64 => "c64",
            El::C128 => "c128",
            El::Int(k) => k.name(),
        };
        match self {
            Ty::Never => write!(f, "never"),
            Ty::Unit => write!(f, "()"),
            Ty::I64 => write!(f, "i64"),
            Ty::F64 => write!(f, "f64"),
            Ty::F32 => write!(f, "f32"),
            Ty::I32 => write!(f, "i32"),
            Ty::C64 => write!(f, "c64"),
            Ty::C128 => write!(f, "c128"),
            Ty::Int(k) => write!(f, "{}", k.name()),
            Ty::Bool => write!(f, "bool"),
            Ty::Char => write!(f, "char"),
            Ty::Arr(El::Char, _) => write!(f, "str"),
            Ty::Arr(El::Rows(r), _) => write!(f, "[{}]", rows_of(*r)),
            Ty::Arr(e, _) => write!(f, "[{}]", el(e)),
            Ty::Obj(_) => write!(f, "record"),
            Ty::Tup(id) => {
                let e: Vec<String> = tuple_elems(*id).iter().map(|t| t.to_string()).collect();
                write!(f, "({})", e.join(", "))
            }
            Ty::Map(id) => {
                let (k, v) = map_kv(*id);
                write!(f, "[{k}: {v}]")
            }
            Ty::Dyn => write!(f, "dynamic"),
            Ty::Shaped(d) => write!(f, "{}", show_shaped(el(&shape_el(*d)), &shape_dims(*d))),
        }
    }
}

/// A specialisation: a function together with its argument types.
pub type Key = (FnId, Vec<Ty>);

/// Pointer identity of an AST node (the AST is immutable while compiling).
/// The expressions whose value is a function's result (their ids and
/// places): block tails, the branches of `if` and `match`, and `return`
/// statements along the way
fn results_block(b: &Block, out: &mut Vec<(usize, Span)>) {
    for st in &b.stmts {
        if let Stmt::Return(Some(e), _) = st {
            results(e, out);
        }
    }
    if let Some(t) = &b.tail {
        results(t, out);
    }
}

fn results(e: &Expr, out: &mut Vec<(usize, Span)>) {
    match &e.kind {
        ExprKind::If { then, els, .. } => {
            results_block(then, out);
            if let Some(x) = els {
                results(x, out);
            }
        }
        ExprKind::Block(b) | ExprKind::Unsafe(b) => results_block(b, out),
        ExprKind::Match { arms, .. } => arms.iter().for_each(|a| results(&a.body, out)),
        _ => out.push((id(e), e.span)),
    }
}

/// Color literals (`#ff8800`, see [`color_of`]) among the values `e` gives
/// (itself, the result of a block, `if` or `match`) where `ann` is declared:
/// where it declares four floats (`[f32 × 4]`, `[f64 × 4]`), each is noted
/// in `out` (true: f64), to be four floats ÷ 255 there.
fn colors_meeting(e: &Expr, ann: &Type, out: &mut IdMap<usize, bool>) {
    if let Some(el) = float4(ann) {
        color_results(e, el == "f64", out);
    }
}

/// The expressions giving `e`'s value: itself, or the results of a block,
/// an `if` or a `match` (a color literal, itself a block, is one).
fn result_exprs<'e>(e: &'e Expr, out: &mut Vec<&'e Expr>) {
    if color_of(e).is_some() {
        return out.push(e);
    }
    match &e.kind {
        ExprKind::If { then, els, .. } => {
            if let Some(t) = &then.tail {
                result_exprs(t, out);
            }
            if let Some(x) = els {
                result_exprs(x, out);
            }
        }
        ExprKind::Block(b) | ExprKind::Unsafe(b) => {
            if let Some(t) = &b.tail {
                result_exprs(t, out);
            }
        }
        ExprKind::Match { arms, .. } => arms.iter().for_each(|a| result_exprs(&a.body, out)),
        _ => out.push(e),
    }
}

fn color_results(e: &Expr, wide: bool, out: &mut IdMap<usize, bool>) {
    let mut rs = Vec::new();
    result_exprs(e, &mut rs);
    for r in rs {
        if color_of(r).is_some() {
            out.insert(id(r), wide);
        }
    }
}

/// [`colors_meeting`] for a function's result declared `ann`: its body's
/// value and every `return`'s (not a lambda's).
fn colors_returned(body: &Block, ann: &Type, out: &mut IdMap<usize, bool>) {
    if float4(ann).is_none() {
        return;
    }
    if let Some(t) = &body.tail {
        colors_meeting(t, ann, out);
    }
    let mut inside = std::collections::HashSet::new();
    body.walk(&mut |e| match &e.kind {
        ExprKind::Lambda { body, .. } => body.walk(&mut |x| {
            inside.insert(id(x));
        }),
        ExprKind::Arms { body, .. } => body.walk(&mut |x| {
            inside.insert(id(x));
        }),
        _ => {}
    });
    fn scan(b: &Block, ann: &Type, out: &mut IdMap<usize, bool>) {
        for st in &b.stmts {
            match st {
                Stmt::Return(Some(e), _) => colors_meeting(e, ann, out),
                Stmt::While { body, .. } => scan(body, ann, out),
                Stmt::LetElse { els, .. } => scan(els, ann, out),
                _ => {}
            }
        }
    }
    scan(body, ann, out);
    body.walk(&mut |e| {
        if inside.contains(&id(e)) {
            return;
        }
        match &e.kind {
            ExprKind::If { then, .. } => scan(then, ann, out),
            ExprKind::Block(b) | ExprKind::Unsafe(b) => scan(b, ann, out),
            _ => {}
        }
    });
}

/// The values of `return` statements anywhere in a function's body (in a
/// loop, a branch taken as a statement), not in its lambdas: a lambda's
/// `return` is the lambda's
fn returns_anywhere(body: &Block, out: &mut Vec<(usize, Span)>) {
    let mut inside = std::collections::HashSet::new();
    body.walk(&mut |e| match &e.kind {
        ExprKind::Lambda { body, .. } => body.walk(&mut |x| {
            inside.insert(id(x));
        }),
        ExprKind::Arms { body, .. } => body.walk(&mut |x| {
            inside.insert(id(x));
        }),
        _ => {}
    });
    let scan = |b: &Block, out: &mut Vec<(usize, Span)>| {
        for st in &b.stmts {
            if let Stmt::Return(Some(e), _) = st {
                results(e, out);
            }
        }
    };
    scan(body, out);
    body.walk(&mut |e| {
        if inside.contains(&id(e)) {
            return;
        }
        match &e.kind {
            ExprKind::If { then, .. } => scan(then, out),
            ExprKind::Block(b) | ExprKind::Unsafe(b) => scan(b, out),
            _ => {}
        }
    });
}

pub fn id<T>(x: &T) -> usize {
    x as *const T as usize
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Spec {
    /// Parameter types after annotation coercion.
    pub params: Vec<Ty>,
    pub ret: Ty,
    /// Type of every expression (by [`id`]).
    pub exprs: IdMap<usize, Ty>,
    /// Type of every `let` binding (by statement [`id`]); joins over assignments.
    pub lets: IdMap<usize, Ty>,
    /// Callee specialisation of every user-function call (by call/each expression id).
    pub calls: IdMap<usize, Key>,
    /// Lambdas: (parameter type, result type) by lambda expression id.
    pub lambdas: IdMap<usize, (Vec<Ty>, Ty)>,
    /// Types of `match` pattern bindings (by pattern id).
    pub binds: IdMap<usize, Ty>,
    /// `let (a, b) = …` element types, by (statement id, position).
    pub tuple_lets: IdMap<(usize, usize), Ty>,
    /// Route-pattern capture types, by (pattern id, capture index).
    pub route_binds: IdMap<(usize, usize), Ty>,
    /// Arguments converted to their parameter's declared list type, by (call
    /// id, argument index): a list of unknown type passed for `xs: [i64]`
    /// (the callee is compiled for `[i64]`, the call converts it).
    pub converts: IdSet<(usize, usize)>,
}

pub struct TypeInfo {
    pub specs: HashMap<Key, Spec>,
    pub errors: Vec<FileDiag>,
    /// Warnings: the program compiles (see [`shaped_as_list`]).
    pub warnings: Vec<FileDiag>,
    /// Arguments of `ui::` functions taken as what the parameter declares
    /// (see [`UiArg`]), by expression: `mimic_check::glyphs::lower`
    /// writes the conversion.
    pub ui_args: IdMap<usize, UiArg>,
    /// Color literals (`#ff8800`) whose value meets four floats declared
    /// (`[f32 × 4]`, `[f64 × 4]`), by expression (true: f64):
    /// `mimic_check::glyphs::lower` writes them as floats ÷ 255.
    pub colors: IdMap<usize, bool>,
}

/// An argument of a `ui::` function given as the parameter did before 0.4.7.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UiArg {
    /// a color as text (`"#888"`, `"red"`) where `[u8 × 4]` is declared: a
    /// warning in 0.4.7, an error in 0.4.8. Text that is no color
    /// `ui::__color_of_text` reads (`"crimson"`, `"var(--accent)"`) goes to
    /// the page's CSS as it is, as before, under this property (the
    /// parameter's name: `color`, `background`)
    TextColor(&'static str),
    /// a number where a `ui::Size` is declared: so many pixels
    Pixels,
}

impl TypeInfo {
    pub fn spec(&self, k: &Key) -> &Spec {
        &self.specs[k]
    }
}

/// Type of an annotation, for checking and coercion.
fn ann_ty(t: &Type) -> Option<Ty> {
    Some(match t {
        Type::Named(n, _) => match n.as_str() {
            "i32" => Ty::I32,
"f32" => Ty::F32,
            "c64" => Ty::C64,
            "c128" => Ty::C128,
            n if Ik::of_name(n).is_some() => Ty::int(Ik::of_name(n)?),
            "i64" | "isize" | "usize" | "cptr" => Ty::I64,
            "f64" => Ty::F64,
            "bool" => Ty::Bool,
            "char" | "c_char" => Ty::Char,
            "str" | "cstr" => Ty::Arr(El::Char, 0),
            "any" => Ty::Dyn,
            _ => return None,
        },
        Type::Array(inner, _) if matches!(&**inner, Type::Named(n, _) if n == "u8") => Ty::Arr(El::U8, 0),
        Type::Sized(inner, n, s) => match ann_ty(&Type::Array(inner.clone(), *s))? {
            Ty::Arr(el, _) => Ty::Arr(el, fixed_len(el, *n as usize)),
            t => t,
        },
        Type::Array(inner, _) => match ann_ty(inner)? {
            Ty::I64 => Ty::Arr(El::I64, 0),
            Ty::F64 => Ty::Arr(El::F64, 0),
            Ty::F32 => Ty::Arr(El::F32, 0),
            Ty::I32 => Ty::Arr(El::I32, 0),
            // (a list of `u4`, `i12`: of the type they are stored as)
            Ty::Int(k) => match k.storage_ty() {
                Ty::I64 => Ty::Arr(El::I64, 0),
                t => Ty::Arr(El::int(t.int_k()?), 0),
            },
            Ty::C64 => Ty::Arr(El::C64, 0),
            Ty::C128 => Ty::Arr(El::C128, 0),
            Ty::Bool => Ty::Arr(El::Bool, 0),
            _ => return None,
        },
        // (a list whose length is named, `[f64 × n]`: a list)
        Type::Shaped(inner, dims, s) if dims.len() == 1 => ann_ty(&Type::Array(inner.clone(), *s))?,
        // (a named dimension: not known here, see [`Walk::dim_binds`])
        Type::Shaped(inner, dims, _) => match ann_ty(inner)? {
            t @ (Ty::I64 | Ty::F64 | Ty::Bool) => shaped(t.el(), &dims.iter().map(|d| d.size() as u32).collect::<Vec<_>>()),
            _ => return None,
        },
        Type::Ptr(..) | Type::App(..) | Type::Tuple(..) => return None,
        Type::Fn(..) => Ty::Dyn, // function values are handles
        Type::Map(..) => return None, // maps: typed by ann_env
    })
}

/// An annotation's type, resolving record/union names from `module`.
pub fn ann_in(p: &Program, module: ModId, t: &Type) -> Option<Ty> {
    ann_env(p, module, t, &[])
}

/// Is the record field declared as `ft` one the code generator stores as
/// bytes ([`set_byte_fields`]: proven to hold bytes only), rather than one
/// the program declares `[u8]` (onto which `push` of a number that is not
/// a byte makes a list of i64)?
pub fn is_byte_field(ft: &Type) -> bool {
    BYTE_FIELDS.with(|b| b.borrow().contains(&(ft as *const Type as usize)))
}

/// An annotation's type with type parameters bound by `env` (`T → i64`).
pub fn ann_env(p: &Program, module: ModId, t: &Type, env: &[(String, Ty)]) -> Option<Ty> {
    let r = ann_env0(p, module, t, env);
    // (a record field the code generator stores as bytes)
    if r == Some(Ty::Arr(El::I64, 0)) && BYTE_FIELDS.with(|b| !b.borrow().is_empty() && b.borrow().contains(&(t as *const Type as usize))) {
        return Some(Ty::Arr(El::U8, 0));
    }
    r
}

fn ann_env0(p: &Program, module: ModId, t: &Type, env: &[(String, Ty)]) -> Option<Ty> {
    if let Type::Named(n, _) = t
        && let Some((_, b)) = env.iter().find(|(m, _)| m == n)
    {
        return Some(*b);
    }
    if let Some(x) = ann_ty(t) {
        return Some(x);
    }
    match t {
        // (quiet lookups: no "did you mean" search for names that may be
        // type parameters or simply unknown here)
        Type::Named(n, _) => match p.lookup(module, &type_path(n)) {
            // a generic type named without arguments: any instance
            Some(Resolved::Type(id)) => Some(obj(id, &vec![Ty::Dyn; p.types[id].decl.params.len()])),
            _ => None,
        },
        Type::App(n, args, _) => match p.lookup(module, &type_path(n)) {
            Some(Resolved::Type(id)) => {
                let want = p.types[id].decl.params.len();
                let mut a: Vec<Ty> = args.iter().map(|x| ann_env(p, module, x, env).unwrap_or(Ty::Dyn)).collect();
                a.resize(want, Ty::Dyn);
                Some(obj(id, &a))
            }
            _ => None,
        },
        Type::Array(inner, _) => Some(Ty::Arr(ann_env(p, module, inner, env)?.el(), 0)),
        Type::Sized(inner, n, _) => {
            let el = ann_env(p, module, inner, env)?.el();
            Some(Ty::Arr(el, fixed_len(el, *n as usize)))
        }
        Type::Shaped(inner, dims, s) if dims.len() == 1 => ann_env(p, module, &Type::Array(inner.clone(), *s), env),
        Type::Shaped(..) => None,
        Type::Map(k, v, _) => Some(map_ty(ann_env(p, module, k, env).unwrap_or(Ty::Dyn), ann_env(p, module, v, env).unwrap_or(Ty::Dyn))),
        Type::Tuple(ts, _) => {
            let elems: Vec<Ty> = ts.iter().map(|t| ann_env(p, module, t, env).unwrap_or(Ty::Dyn)).collect();
            Some(Ty::Tup(tuple_id(&elems)))
        }
        Type::Ptr(..) => None,
        Type::Fn(..) => Some(Ty::Dyn),
    }
}

/// Whether `t` declares a sized list of floats longer than registers hold
/// (`[f64 × 81]`): integers given to one are converted where it is bound.
pub fn long_floats(t: Option<&Type>) -> bool {
    matches!(t, Some(Type::Sized(inner, n, _)) if *n as usize > MAX_FIXED && matches!(&**inner, Type::Named(e, _) if e == "f64"))
}

/// Coerce a value of type `got` into a slot annotated `ann` (user types allowed).
pub fn coerce_in(p: &Program, module: ModId, ann: Option<&Type>, got: Ty) -> Result<Ty, String> {
    coerce_env(p, module, ann, got, &[])
}

/// [`coerce_in`] with type parameters bound by `env`.
pub fn coerce_env(p: &Program, module: ModId, ann: Option<&Type>, got: Ty, env: &[(String, Ty)]) -> Result<Ty, String> {
    let Some(t) = ann else { return Ok(got) };
    // a sized list declared (`[f64 × 3]`): a list of another known length is
    // refused; any other list becomes one of that length (its length
    // checked, and integers made floats, where it is bound). (Only where it
    // is written: a length the compiler worked out, as a record's built
    // from a literal, stays a fact about that value, not a rule.)
    if let Type::Sized(..) = t
        && let Some(a @ Ty::Arr(el, n)) = ann_env(p, module, t, env)
        && n > 0
    {
        if let Ty::Arr(_, m) = got
            && m > 0
            && m != n
        {
            return Err(format!("expected a list of {n}, found a list of {m}"));
        }
        let r = coerce_ty(Ty::Arr(el, 0), got)?;
        // longer than registers hold: the list as it was given, with its
        // length; integers given to `[f64 × n]` made floats where bound
        // (the binding, the call or the result converts them), as a
        // shorter list's are
        if n as usize > MAX_FIXED {
            return Ok(match r {
                Ty::Arr(El::I64 | El::Bool, _) if el == El::F64 => Ty::Arr(El::F64, fixed_len(El::F64, n as usize)),
                Ty::Arr(e, _) => Ty::Arr(e, fixed_len(e, n as usize)),
                r => r,
            });
        }
        return Ok(a);
    }
    match ann_env(p, module, t, env) {
        Some(a) => coerce_to(p, a, got),
        None => coerce(ann, got),
    }
}

/// Coerce a value of type `got` into a slot of type `a`.
pub fn coerce_to(p: &Program, a: Ty, got: Ty) -> Result<Ty, String> {
    match a {
        Ty::Dyn => Ok(Ty::Dyn),
        Ty::Shaped(..) => coerce_shaped(a, got),
        // a map: its keys and values each as the annotation says
        Ty::Map(ia) => match got {
            Ty::Never | Ty::Dyn => Ok(a),
            Ty::Map(ig) => {
                let ((ka, va), (kg, vg)) = (map_kv(ia), map_kv(ig));
                let k = if kg == Ty::Never { Ok(ka) } else { coerce_to(p, ka, kg) };
                let v = if vg == Ty::Never { Ok(va) } else { coerce_to(p, va, vg) };
                match (k, v) {
                    (Ok(_), Ok(_)) => Ok(a),
                    (Err(m), _) => Err(format!("{}: its keys: {m}", show(p, a))),
                    (_, Err(m)) => Err(format!("{}: its values: {m}", show(p, a))),
                }
            }
            g => Err(format!("expected {}, found {}", show(p, a), show(p, g))),
        },
        Ty::Obj(_) | Ty::Tup(_) | Ty::Arr(El::Obj(_) | El::Str | El::Tup(_) | El::Rows(_), _) => match got {
            Ty::Never | Ty::Dyn => Ok(a),
            Ty::Arr(El::Dyn, _) if matches!(a, Ty::Arr(_, _)) => Ok(a),
            g if compatible(a, g) => Ok(refine(a, g)),
            g => Err(format!("expected {}, found {}", show(p, a), show(p, g))),
        },
        _ => coerce_ty(a, got),
    }
}

/// A value of type `got` given to an array of rank 2 or more `a`: one of
/// the same rank whose known dimensions agree, its elements made those of
/// `a` (integers given to `[f64 × _ × _]` become floats where it is bound);
/// one whose type is not known is checked when the program runs.
fn coerce_shaped(a: Ty, got: Ty) -> Result<Ty, String> {
    let Ty::Shaped(ia) = a else { return Ok(a) };
    let (ea, da) = (shape_el(ia), shape_dims(ia));
    match got {
        Ty::Never | Ty::Dyn => Ok(a),
        Ty::Shaped(ig) => {
            let (eg, dg) = (shape_el(ig), shape_dims(ig));
            let el_ok = ea == eg || (ea == El::F64 && matches!(eg, El::I64 | El::Bool)) || (ea == El::I64 && eg == El::Bool);
            if !el_ok {
                return Err(format!("expected {}, found {}", a, got));
            }
            if da.len() != dg.len() {
                return Err(format!("expected {} (an array of {} dimensions), found {} (of {})", a, da.len(), got, dg.len()));
            }
            if let Some(k) = (0..da.len()).find(|&k| dims_clash(da[k], dg[k])) {
                return Err(format!("expected {}, found {}: dimension {k} is {}, not {}", a, got, show_dim(dg[k]), show_dim(da[k])));
            }
            Ok(shaped_ty(ea, &join_dims(&da, &dg)))
        }
        Ty::Arr(El::Rows(_), _) => Err(format!(
            "expected {}, found {}: a list of rows is not an array made by `⥊` (make one with `xs ⥊ [rows cols]`, or declare the parameter `{}`)",
            a,
            got,
            rows_decl(ea, da.len())
        )),
        g => Err(format!("expected {} (an array of {} dimensions made by `⥊`), found {}", a, da.len(), g)),
    }
}

/// The sizes a call gives `d`'s named dimensions (`[f64 × n × k]`), from
/// arguments of types `args`: each the first known one (a number, or a
/// caller's name), 0 where none is. And the first argument whose known
/// size for a name differs from the one bound before, with the message.
fn dim_binds(d: &FnDecl, args: &[Ty]) -> (Vec<(String, u32)>, Option<(usize, String)>) {
    let mut binds: Vec<(String, u32, String)> = Vec::new();
    let mut clash = None;
    let place = |prm: &str, k: usize, rank: usize| if rank == 1 { format!("in `{prm}` (its length)") } else { format!("in `{prm}` (dimension {k})") };
    for (i, prm) in d.params.iter().enumerate() {
        let Some(Type::Shaped(_, dims, _)) = &prm.ty else { continue };
        let got: Vec<u32> = match args.get(i) {
            Some(Ty::Shaped(id)) if shape_dims(*id).len() == dims.len() => shape_dims(*id),
            Some(Ty::Arr(_, n)) if dims.len() == 1 => vec![*n],
            _ => vec![0; dims.len()],
        };
        for (k, dm) in dims.iter().enumerate() {
            let Dim::Name(n) = dm else { continue };
            let v = got[k];
            match binds.iter_mut().find(|(m, ..)| m == n) {
                None => binds.push((n.clone(), v, place(&prm.name, k, dims.len()))),
                Some((_, b, at)) if *b == 0 => {
                    *b = v;
                    *at = place(&prm.name, k, dims.len());
                }
                Some((_, b, at)) => {
                    if clash.is_none() && v != 0 && *b != v && !is_sym(v) && !is_sym(*b) {
                        clash = Some((i, format!("the size `{n}` is {b} {at} but {v} {}", place(&prm.name, k, dims.len()))));
                    }
                }
            }
        }
    }
    (binds.into_iter().map(|(n, v, _)| (n, v)).collect(), clash)
}

/// A parameter's type `t` (declared `ann`) with its named dimensions not
/// known from the argument set to the names' symbols. (Not to a size
/// another argument gives the name: that is checked as the function
/// starts, with the message naming both sizes.)
fn named_dims(ann: Option<&Type>, t: Ty, binds: &[(String, u32)]) -> Ty {
    let (Some(Type::Shaped(_, dims, _)), Ty::Shaped(id)) = (ann, t) else { return t };
    let mut got = shape_dims(id);
    if got.len() != dims.len() {
        return t;
    }
    for (k, dm) in dims.iter().enumerate() {
        if let Dim::Name(n) = dm
            && got[k] == 0
            && let Some(&(_, b)) = binds.iter().find(|(m, _)| m == n)
            && is_sym(b)
        {
            got[k] = b;
        }
    }
    shaped_ty(shape_el(id), &got)
}

/// `[[f64]]` for rank 2 (lists of rows of `el`, nested `rank` deep).
fn rows_decl(el: El, rank: usize) -> String {
    let inner = Ty::of_el(el).to_string();
    format!("{}{inner}{}", "[".repeat(rank), "]".repeat(rank))
}

/// The function and parameter a lambda lifted by desugar was given to
/// (`apply·fn3·f`: `apply`, `f`).
fn hidden_lambda(name: &str) -> Option<(String, String)> {
    let mut it = name.split('·');
    let (g, n, prm) = (it.next()?, it.next()?, it.next()?);
    (n.starts_with("fn") && it.next().is_none()).then(|| (g.to_string(), prm.to_string()))
}

/// A type for messages, naming user types.
pub fn show(p: &Program, t: Ty) -> String {
    match t {
        Ty::Obj(id) => {
            let name = &p.types[obj_tid(id)].name;
            let args = obj_args(id);
            if args.is_empty() || args.iter().all(|t| *t == Ty::Dyn) {
                return name.clone();
            }
            let a: Vec<String> = args.iter().map(|t| if matches!(t, Ty::Never | Ty::Dyn) { "_".into() } else { show(p, *t) }).collect();
            format!("{name}[{}]", a.join(", "))
        }
        Ty::Arr(El::Obj(id), _) => format!("[{}]", show(p, Ty::Obj(id))),
        Ty::Arr(El::Tup(id), _) => format!("[{}]", show(p, Ty::Tup(id))),
        Ty::Arr(El::Rows(r), _) => format!("[{}]", show(p, rows_of(r))),
        Ty::Arr(El::Str, _) => "[str]".into(),
        Ty::Tup(id) => format!("({})", tuple_elems(id).iter().map(|t| show(p, *t)).collect::<Vec<_>>().join(", ")),
        Ty::Map(id) => {
            let (k, v) = map_kv(id);
            format!("[{}: {}]", show(p, k), show(p, v))
        }
        other => other.to_string(),
    }
}

/// Coerce a value of type `got` into a slot annotated `ann`.
/// Scalars convert (i64→f64, bool→i64); arrays must already be compatible.
/// `Dyn` is accepted (checked at run time). Returns the slot's type.
pub fn coerce(ann: Option<&Type>, got: Ty) -> Result<Ty, String> {
    let Some(a) = ann.and_then(ann_ty) else { return Ok(got) };
    coerce_ty(a, got)
}

/// [`coerce`] for an already-resolved scalar or array type.
fn coerce_ty(a: Ty, got: Ty) -> Result<Ty, String> {
    if let Ty::Shaped(..) = a {
        return coerce_shaped(a, got);
    }
    // a matrix where a list is declared (`[f64]`): taken the dynamic way, as
    // before it had a type (a warning in 0.4.6, see [`shaped_as_list`]; an
    // error in 0.4.7)
    if matches!(a, Ty::Arr(..)) && a != Ty::Arr(El::Char, 0) && matches!(got, Ty::Shaped(..)) {
        return coerce_ty(a, Ty::Dyn);
    }
    // a list of anything (e.g. an unbound `[T]`) takes any list
    if a == Ty::Arr(El::Dyn, 0) && matches!(got, Ty::Arr(_, _) | Ty::Never | Ty::Dyn) {
        return Ok(got);
    }
    // (an array of rank 2 or more given to a list of anything: as the
    // runtime holds it, of no fixed type there, as before it had one)
    if a == Ty::Arr(El::Dyn, 0) && matches!(got, Ty::Shaped(..)) {
        return Ok(Ty::Dyn);
    }
    if a == Ty::Dyn {
        return Ok(Ty::Dyn); // `any` accepts every value (boxed)
    }
    let ok = matches!(
        (a, got),
        (_, Ty::Never | Ty::Dyn)
            | (Ty::I64, Ty::I64 | Ty::Bool | Ty::I32 | Ty::Int(_))
            | (Ty::F64, Ty::I64 | Ty::F64 | Ty::Bool | Ty::F32 | Ty::I32 | Ty::Int(_))
            | (Ty::F32, Ty::I64 | Ty::F64 | Ty::Bool | Ty::F32 | Ty::I32 | Ty::Int(_))
            | (Ty::I32 | Ty::Int(_), Ty::I64 | Ty::Bool | Ty::I32 | Ty::Int(_))
            | (Ty::C64 | Ty::C128, Ty::I64 | Ty::F64 | Ty::Bool | Ty::F32 | Ty::I32 | Ty::C64 | Ty::C128 | Ty::Int(_))
            | (Ty::Arr(El::C64 | El::C128, _), Ty::Arr(El::I64 | El::F64 | El::Bool | El::F32 | El::I32 | El::C64 | El::C128 | El::Dyn | El::Int(_) | El::U8, _))
            | (Ty::Arr(El::F32 | El::I32 | El::Int(_), _), Ty::Arr(El::I64 | El::F64 | El::Bool | El::F32 | El::I32 | El::Dyn | El::Int(_) | El::U8, _))
            | (Ty::Arr(El::F64, _), Ty::Arr(El::F32 | El::I32 | El::Int(_) | El::U8, _))
            | (Ty::Arr(El::I64, _), Ty::Arr(El::I32 | El::Int(_) | El::U8, _))
            | (Ty::Arr(El::U8, _), Ty::Arr(El::I64 | El::Bool | El::I32 | El::Int(_), _))
            | (Ty::Bool, Ty::Bool)
            | (Ty::Char, Ty::Char)
            | (Ty::Arr(El::Char, _), Ty::Arr(El::Char | El::Dyn, _))
            | (Ty::Arr(El::I64, _), Ty::Arr(El::I64 | El::Bool | El::Dyn, _))
            | (Ty::Arr(El::F64, _), Ty::Arr(El::I64 | El::F64 | El::Bool | El::Dyn, _))
            | (Ty::Arr(El::Bool, _), Ty::Arr(El::Bool | El::Dyn, _))
            | (Ty::Arr(El::U8, _), Ty::Arr(El::U8 | El::Dyn, _))
    );
    if !ok {
        return Err(format!("expected {a}, found {got}"));
    }
    Ok(match (a, got) {
        // lists of f32 or i32 (and from them): converted to the annotation
        (Ty::Arr(e @ (El::F32 | El::I32 | El::C64 | El::C128 | El::Int(_)), _), g) if g != Ty::Never && g != Ty::Arr(e, 0) => Ty::Arr(e, 0),
        // (bytes from a list of other whole numbers: converted, a value
        // outside 0 … 255 stopping the program, as `bytes::from`)
        (Ty::Arr(El::U8, _), Ty::Arr(El::I64 | El::Bool | El::I32 | El::Int(_), _)) => Ty::Arr(El::U8, 0),
        (Ty::Arr(El::F64 | El::I64, _), Ty::Arr(El::F32 | El::I32 | El::Int(_) | El::U8, _)) => a,
        // a list of a kind not known bound where a list of numbers is
        // declared (`let v: [u8] = push(bs, 300)`): the declared list, made
        // and checked where it is bound (mim_list_as), as one of another
        // known kind is; it kept the value's unknown type, and its
        // declaration went unchecked
        (Ty::Arr(El::I64 | El::F64 | El::Bool | El::U8, _), Ty::Dyn | Ty::Arr(El::Dyn, _)) => a,
        (Ty::Arr(_, _), g) if g != Ty::Dyn && g != Ty::Never => g, // arrays: a check, not a conversion
        (Ty::Arr(_, _), _) => got,
        (scalar, _) => scalar,
    })
}

/// C return type of an extern function.
fn ctype_ty(t: Option<&Type>) -> Ty {
    match t {
        None => Ty::Unit,
        Some(Type::Named(n, _)) => match n.as_str() {
            "f32" | "f64" => Ty::F64,
            "bool" => Ty::Bool,
            "cstr" => Ty::Arr(El::Char, 0),
            // (C's sized whole numbers: of their type; an `int`, i32, an
            // i64 as before)
            "i8" | "i16" | "u8" | "u16" | "u32" | "u64" => Ik::of_name(n).map_or(Ty::I64, Ty::Int),
            _ => Ty::I64,
        },
        Some(_) => Ty::Dyn,
    }
}

/// Infer types for every specialisation reachable from `roots`.
pub fn infer(p: &Program, roots: &[Key]) -> TypeInfo {
    infer_on(p, roots, mimic_syntax::par::parallel_infer())
}

/// What inference found, written out the same in any process: every
/// specialisation (in the order of its key), its types by expression (by
/// the expression's place in its function, not its address), its calls and
/// lambdas, the other types it gave, the messages, and the interned types
/// by id (for tests that compare one thread with many, type ids included).
#[doc(hidden)]
pub fn describe(p: &Program, info: &TypeInfo) -> String {
    use std::fmt::Write;
    let mut out = String::new();
    let mut keys: Vec<(String, &Key)> = info.specs.keys().map(|k| (format!("{k:?}"), k)).collect();
    keys.sort_by(|a, b| a.0.cmp(&b.0));
    for (shown, k) in keys {
        let s = &info.specs[k];
        let mut place: HashMap<usize, usize> = HashMap::new();
        if let FnKind::User(d) = &p.fns[k.0].kind {
            d.body.walk(&mut |e: &Expr| {
                let n = place.len();
                place.entry(id(e)).or_insert(n);
            });
        }
        let at = |e: &usize| place.get(e).map_or("?".to_string(), |n| n.to_string());
        let sorted = |mut v: Vec<String>| {
            v.sort();
            v.join(" ")
        };
        let _ = writeln!(out, "{shown} {:?} -> {:?}", s.params, s.ret);
        let _ = writeln!(out, "  exprs {}", sorted(s.exprs.iter().map(|(e, t)| format!("{}:{t:?}", at(e))).collect()));
        let _ = writeln!(out, "  calls {}", sorted(s.calls.iter().map(|(e, c)| format!("{}:{c:?}", at(e))).collect()));
        let _ = writeln!(out, "  lambdas {}", sorted(s.lambdas.iter().map(|(e, l)| format!("{}:{l:?}", at(e))).collect()));
        let _ = writeln!(out, "  lets {}", sorted(s.lets.values().map(|t| format!("{t:?}")).collect()));
        let _ = writeln!(out, "  binds {}", sorted(s.binds.values().chain(s.tuple_lets.values()).chain(s.route_binds.values()).map(|t| format!("{t:?}")).collect()));
        let _ = writeln!(out, "  converts {}", s.converts.len());
    }
    for d in info.errors.iter().chain(&info.warnings) {
        let _ = writeln!(out, "said {} {} {}", d.file, d.diag.span.start, d.diag.msg);
    }
    let _ = writeln!(out, "ui {} colors {}", info.ui_args.len(), info.colors.len());
    let _ = writeln!(out, "tuples {:?}", TUPLES.read().unwrap().items);
    let _ = writeln!(out, "shapes {:?}", SHAPES.read().unwrap().items);
    let _ = writeln!(out, "syms {:?}", SYMS.read().unwrap().items);
    let _ = writeln!(out, "rows {:?}", ROWS.read().unwrap().items);
    let _ = writeln!(out, "instances {:?}", INSTANCES.read().unwrap().items);
    out
}

/// [`infer`], its walks tried on all threads or not (`MIMIC_PAR_INFER`):
/// the same answer either way.
#[doc(hidden)]
pub fn infer_on(p: &Program, roots: &[Key], threads: bool) -> TypeInfo {
    let long = LONG.with(|l| l.replace(true));
    // (on one of the threads already, the waves would run on it one walk
    // after another, each tried and then taken or walked again: one thread's
    // way is quicker)
    let (mut info, order) = infer_long(p, roots, threads && mimic_syntax::par::threads() > 1 && !mimic_syntax::par::on_worker());
    LONG.with(|l| l.set(long));
    // the lengths the compiler keeps: none longer than MAX_FIXED. Which
    // specialisations have a longer one is found on all threads (reading
    // the tables only); those are rewritten in their order, one after
    // another, as the types that makes are given ids in that order
    if !long {
        let longer = mimic_syntax::par::map(&order, |_, k| info.specs.get(k).is_some_and(spec_has_long));
        for (k, _) in order.iter().zip(longer).filter(|(_, l)| *l) {
            if let Some(s) = info.specs.get_mut(k) {
                regs_only_spec(s);
            }
        }
    }
    info
}

/// Whether a type holds a list longer than [`MAX_FIXED`] (what
/// [`regs_only`] changes; it reads the tables only).
fn has_long(t: Ty) -> bool {
    match t {
        Ty::Arr(El::Rows(r), n) => n as usize > MAX_FIXED || has_long(rows_of(r)),
        Ty::Arr(_, n) => n as usize > MAX_FIXED,
        Ty::Tup(id) => tuple_elems(id).into_iter().any(has_long),
        Ty::Map(id) => {
            let (k, v) = map_kv(id);
            has_long(k) || has_long(v)
        }
        Ty::Obj(id) if id & INST != 0 => obj_args(id).into_iter().any(has_long),
        _ => false,
    }
}

/// Whether [`regs_only_spec`] changes a specialisation.
fn spec_has_long(s: &Spec) -> bool {
    s.params.iter().chain([&s.ret]).chain(s.exprs.values()).chain(s.lets.values()).chain(s.binds.values()).chain(s.tuple_lets.values()).chain(s.route_binds.values()).any(|t| has_long(*t))
        || s.lambdas.values().any(|(ps, t)| ps.iter().chain([t]).any(|t| has_long(*t)))
}

/// The types of a specialisation with [`regs_only`] lengths. (Its key's
/// arguments have them already: see `call_user`.)
fn regs_only_spec(s: &mut Spec) {
    let r = |t: &mut Ty| *t = regs_only(*t);
    s.params.iter_mut().for_each(r);
    r(&mut s.ret);
    s.exprs.values_mut().for_each(r);
    s.lets.values_mut().for_each(r);
    s.binds.values_mut().for_each(r);
    s.tuple_lets.values_mut().for_each(r);
    s.route_binds.values_mut().for_each(r);
    for (ps, t) in s.lambdas.values_mut() {
        ps.iter_mut().for_each(r);
        r(t);
    }
}

/// (and the specialisations in the order they were found)
fn infer_long(p: &Program, roots: &[Key], threads: bool) -> (TypeInfo, Vec<Key>) {
    let mut inf = Infer {
        p,
        threads,
        specs: HashMap::new(),
        order: Vec::new(),
        errors: Vec::new(),
        report: false,
        ui_args: IdMap::default(),
        ui_warnings: Vec::new(),
        colors: IdMap::default(),
        float4_lets: IdMap::default(),
        seen: Seen::default(),
        tally: Tally::default(),
    };
    for r in roots {
        inf.ensure(r.clone());
    }
    let clock = std::time::Instant::now();
    for _ in 0..64 {
        if !inf.pass() {
            break;
        }
    }
    let settling = clock.elapsed();
    // final pass: only now are types stable enough to report errors
    inf.report = true;
    inf.pass();
    let reporting = clock.elapsed() - settling;
    PAR_COUNTS[0].fetch_add(inf.tally.ids, std::sync::atomic::Ordering::Relaxed);
    PAR_COUNTS[1].fetch_add(inf.tally.ahead, std::sync::atomic::Ordering::Relaxed);
    if threads && std::env::var_os("MIMIC_DEBUG_PHASES").is_some() {
        let t = &inf.tally;
        let ms = |d: std::time::Duration| d.as_secs_f64() * 1e3;
        eprintln!(
            "mimic: inference: passes {:.2} ms, the pass that reports {:.2} ms: {} waves, {} walks tried on the threads ({:.2} ms), taken in order ({:.2} ms), of them walked again {} (a result read changed) ({:.2} ms; {} times several at once) and {} with the types' ids changed; before that, {} tried again in {} rounds ({:.2} ms); taking in {:.2} ms",
            ms(settling), ms(reporting), t.waves, t.tried, ms(t.trying), ms(t.taking), t.read, ms(t.again), t.batches, t.ids, t.ahead, t.rounds, ms(t.rounds_time), ms(t.take_time)
        );
    }
    let mut seen = std::collections::HashSet::new();
    let mut errors: Vec<FileDiag> = inf.errors.into_iter().filter(|e| seen.insert((e.file, e.diag.span.start, e.diag.msg.clone()))).collect();
    errors.extend(shaped_as_list(p, &inf.specs));
    let mut seen = std::collections::HashSet::new();
    let mut warnings: Vec<FileDiag> = inf.ui_warnings.into_iter().filter(|w| seen.insert((w.file, w.diag.span.start))).collect();
    warnings.extend(range_sums(p));
    (TypeInfo { specs: inf.specs, errors, warnings, ui_args: inf.ui_args, colors: inf.colors }, inf.order)
}

/// How an argument of type `t` is taken by a parameter of a `ui::` function
/// declared `ann` (a color as text, a size as a number), if it is.
fn ui_arg(p: &Program, f: FnId, name: &str, ann: Option<&Type>, t: Ty) -> Option<UiArg> {
    let m = &p.mods[p.fns[f].module];
    if m.name != "ui" || m.package != "std" {
        return None;
    }
    match ann? {
        Type::Sized(el, 4, _) if matches!(&**el, Type::Named(n, _) if n == "u8") && t == Ty::Arr(El::Char, 0) => Some(UiArg::TextColor(if name == "background" { "background" } else { "color" })),
        Type::Named(n, _) if n == "Size" && (t.is_int() || matches!(t, Ty::F64 | Ty::F32)) => Some(UiArg::Pixels),
        _ => None,
    }
}

/// Whether an annotation declares a list (`[f64]`, `[i64 × 3]`), not text.
fn list_ann(t: Option<&Type>) -> bool {
    matches!(t, Some(Type::Array(..) | Type::Sized(..)))
}

/// Matrices made by `⥊` (`[f64 × _ × _]`) given where a list is declared
/// (`[f64]`): a parameter, a `let`, a record field or a function's result.
/// An error (a warning in 0.4.6, when they were taken the dynamic way).
fn shaped_as_list(p: &Program, specs: &HashMap<Key, Spec>) -> Vec<FileDiag> {
    let mut keys: Vec<&Key> = specs.keys().collect();
    keys.sort_by_key(|k| k.0);
    // (each specialisation's on its own, on all threads; each place said once)
    let found = mimic_syntax::par::map(&keys, |_, k| {
        let mut out: Vec<FileDiag> = Vec::new();
        let f = &p.fns[k.0];
        let FnKind::User(d) = &f.kind else { return out };
        if p.mods[f.module].package == "std" && p.root_package != "std" {
            return out;
        }
        let spec = &specs[k];
        let ty = |e: &Expr| spec.exprs.get(&id(e)).copied();
        let mut warn = |t: Option<Ty>, span: Span| {
            if let Some(Ty::Shaped(sid)) = t {
                let rank = shape_dims(sid).len();
                let decl = show_shaped(&Ty::of_el(shape_el(sid)).to_string(), &vec![0; rank]);
                let diag = Diag::new(&C::TYPE_MISMATCH, format!("a list has one dimension, this array {rank}: declare it `{decl}`"), span)
                    .note("a matrix made by `⥊` is not a list (`[f64]`): its type has a dimension for each of its own");
                out.push(FileDiag { file: f.file, diag });
            }
        };
        // the function's result
        if list_ann(d.ret.as_ref()) {
            let mut rs = Vec::new();
            results_block(&d.body, &mut rs);
            for (rid, span) in rs {
                warn(spec.exprs.get(&rid).copied(), span);
            }
        }
        d.body.walk(&mut |e| match &e.kind {
            ExprKind::Call { args, .. } => {
                if let Some((cf, _)) = spec.calls.get(&id(e))
                    && let FnKind::User(cd) = &p.fns[*cf].kind
                {
                    for (a, prm) in args.iter().zip(&cd.params) {
                        if list_ann(prm.ty.as_ref()) {
                            warn(ty(a), a.span);
                        }
                    }
                }
            }
            ExprKind::Record { fields, .. } => {
                if let Some(Ty::Obj(oid)) = ty(e)
                    && let TypeKind::Record(fs) = &p.types[obj_tid(oid)].decl.kind
                {
                    for (n, x, _) in fields {
                        if fs.iter().any(|(fname, ft, _)| fname == n && list_ann(Some(ft))) {
                            warn(ty(x), x.span);
                        }
                    }
                }
            }
            _ => {}
        });
        // `let xs: [f64] = …` in every block of the body
        let mut blocks: Vec<*const Block> = vec![&d.body];
        d.body.walk(&mut |e| match &e.kind {
            ExprKind::Block(b) | ExprKind::Unsafe(b) | ExprKind::If { then: b, .. } | ExprKind::Arms { body: b, .. } => blocks.push(b),
            _ => {}
        });
        let mut i = 0;
        while i < blocks.len() {
            // SAFETY: the blocks are parts of `d`'s body, borrowed for this call
            let b = unsafe { &*blocks[i] };
            for st in &b.stmts {
                if let Stmt::Let { ty: t, value, .. } = st
                    && list_ann(t.as_ref())
                {
                    warn(ty(value), value.span);
                }
            }
            i += 1;
        }
        out
    });
    let mut seen = std::collections::HashSet::new();
    found.into_iter().flatten().filter(|w| seen.insert((w.file, w.diag.span.start, w.diag.span.line))).collect()
}

/// Warnings for an index that is a range with arithmetic written after its
/// end, `xs[k ‥ k + 3]`: a glyph takes the operand right after it, so
/// that is `xs[(k ‥ k) + 3]`, an empty slice, where `xs[k ‥ (k + 3)]` was
/// most likely meant. A range in parentheses, `xs[(0 ‥ n) + k]`, is
/// written as meant and left alone.
fn range_sums(p: &Program) -> Vec<FileDiag> {
    // (each function's on its own, on all threads)
    let found = mimic_syntax::par::map(&p.fns, |_, f| {
        let mut out = Vec::new();
        let FnKind::User(d) = &f.kind else { return out };
        if p.mods[f.module].package == "std" && p.root_package != "std" {
            return out;
        }
        d.body.walk(&mut |e| {
            let ExprKind::Index { index, .. } = &e.kind else { return };
            let ExprKind::Binary { op, lhs, .. } = &index.kind else { return };
            let ExprKind::Prim { prim: Prim::Range, args } = &lhs.kind else { return };
            let [_, hi] = args.as_slice() else { return };
            // (in parentheses, the range's span reaches past its end's)
            if lhs.span.end != hi.span.end || !matches!(op, BinOp::Add | BinOp::Sub | BinOp::Mul | BinOp::Div | BinOp::IntDiv | BinOp::Mod) {
                return;
            }
            let sign = match op {
                BinOp::Add => "+",
                BinOp::Sub => "-",
                BinOp::Mul => "×",
                BinOp::Div => "÷",
                BinOp::IntDiv => "div",
                _ => "%",
            };
            let mut diag = Diag::new(&C::PRIM_USAGE, format!("this index is `(a ‥ b) {sign} c`: the range ends at `b`, not at `b {sign} c`"), index.span)
                .note(format!("a glyph takes the operand right after it, so `a ‥ b {sign} c` is `(a ‥ b) {sign} c`"))
                .help(format!("write `a ‥ (b {sign} c)` for the range up to `b {sign} c`, or `(a ‥ b) {sign} c` if that is what you meant"));
            diag.severity = mimic_syntax::Severity::Warning;
            out.push(FileDiag { file: f.file, diag });
        });
        out
    });
    found.into_iter().flatten().collect()
}

/// Default roots: the entry point, every fully annotated function (so type
/// errors in uncalled code are still found), and library exports.
pub fn default_roots(p: &Program, library: bool) -> Vec<Key> {
    let mut roots = Vec::new();
    if let Some(e) = p.entry() {
        roots.push((e, vec![]));
    }
    for (fid, f) in p.fns.iter().enumerate() {
        let FnKind::User(d) = &f.kind else { continue };
        // the standard library is checked where programs reach it, not as a whole
        if p.mods[f.module].package == "std" && p.root_package != "std" {
            continue;
        }
        let tys: Option<Vec<Ty>> = d.params.iter().map(|prm| prm.ty.as_ref().and_then(|t| ann_in(p, f.module, t))).collect();
        if let Some(tys) = tys
            && !tys.is_empty()
        {
            roots.push((fid, tys));
        }
        if library && f.is_pub && p.mods[f.module].package == p.root_package {
            roots.push((fid, vec![Ty::Dyn; d.params.len()]));
        }
        // tests are checked like the rest of the program
        if d.name.starts_with("test ") && p.mods[f.module].package == p.root_package {
            roots.push((fid, vec![]));
        }
    }
    roots
}

/// The program's tests (`test "…" { }`), in source order: function and
/// shown name (`name`, or `module::path › name` outside `main`).
pub fn tests(p: &Program) -> Vec<(FnId, String)> {
    let mut out = Vec::new();
    for (fid, f) in p.fns.iter().enumerate() {
        let FnKind::User(d) = &f.kind else { continue };
        if !d.name.starts_with("test ") || p.mods[f.module].package != p.root_package {
            continue;
        }
        let name = &d.name[5..];
        let path = p.mod_path(f.module);
        let shown = if path.len() <= 1 || path.last().is_some_and(|m| m == "main") { name.to_string() } else { format!("{} › {name}", path[1..].join("::")) };
        out.push((fid, shown));
    }
    out
}

struct Infer<'p> {
    p: &'p Program,
    /// walks tried on all threads (see [`Infer::pass_on_threads`])
    threads: bool,
    specs: HashMap<Key, Spec>,
    order: Vec<Key>,
    errors: Vec<FileDiag>,
    report: bool,
    ui_args: IdMap<usize, UiArg>,
    ui_warnings: Vec<FileDiag>,
    /// see [`TypeInfo::colors`]
    colors: IdMap<usize, bool>,
    /// `let`s declared as four floats (by statement: true for f64), for a
    /// color assigned to one later
    float4_lets: IdMap<usize, bool>,
    /// What [`Infer::pass`] needs to leave out a specialisation whose walk
    /// would give what it gave last time (by its index in `order`)
    seen: Seen,
    /// walks tried on the threads; of those, walked again because a result
    /// they read changed, or because a type they added has another id in
    /// their turn (`MIMIC_DEBUG_PHASES` says them)
    tally: Tally,
}

/// Of the inferences on threads in this process: the walks taken with the
/// types' ids rewritten, and the walks tried again reading the results of
/// those before them (for tests: that those ways are taken).
static PAR_COUNTS: [std::sync::atomic::AtomicUsize; 2] = [const { std::sync::atomic::AtomicUsize::new(0) }; 2];

/// See [`PAR_COUNTS`].
pub fn parallel_counts() -> (usize, usize) {
    (PAR_COUNTS[0].load(std::sync::atomic::Ordering::Relaxed), PAR_COUNTS[1].load(std::sync::atomic::Ordering::Relaxed))
}

/// What [`Infer::pass_on_threads`] did, for `MIMIC_DEBUG_PHASES`.
#[derive(Default)]
struct Tally {
    /// waves; walks tried; walked again as a result read changed; walked
    /// again as a type's id is another
    waves: usize,
    tried: usize,
    read: usize,
    ids: usize,
    /// time trying walks (all threads), taking them in order, walking
    /// again in order
    trying: std::time::Duration,
    taking: std::time::Duration,
    again: std::time::Duration,
    /// walks tried again together (see [`AGAIN`])
    batches: usize,
    /// rounds of walks tried again reading the results of those before
    /// them, and walks so tried (see [`Ahead`])
    rounds: usize,
    ahead: usize,
    /// time in those rounds, and in [`Infer::take`]
    rounds_time: std::time::Duration,
    take_time: std::time::Duration,
}

/// A walk tried on a thread: its answer, what it found and read, what it
/// added to the tables, whether its answer is its last one.
type Tried = (Spec, Acc, Option<Added>, bool);

/// The results a wave's walks tried give, where they differ from the
/// results as they are (and the walk added no type): a walk tried again
/// reads these of the walks before it in the wave, as it would in its turn
/// if they are taken as tried. Whether they are is checked when it is taken
/// ([`Infer::still`]), as for any walk tried.
struct Ahead {
    /// the wave's first specialisation
    start: usize,
    /// by place in the wave
    rets: Vec<Option<Ty>>,
}

/// How many times a wave's walks are tried again against the results the
/// walks before them give, before they are taken in order.
const AHEAD_ROUNDS: usize = 16;

/// Walks to walk again in order, the one in its turn and those after it
/// that read a result changed since, from which they are tried again at
/// once on all threads instead of one after another.
const AGAIN: usize = 4;

/// A specialisation's walk depends only on its own previous answer and on
/// the results of the specialisations it calls. One whose last walk changed
/// nothing, and none of whose callees has changed since that walk began,
/// would give the same answer again: a pass leaves it out. Passes then cost
/// what changes, not the whole program each time (a pass over everything,
/// up to 64 of them, made checking grow faster than the program).
#[derive(Default)]
struct Seen {
    index: QuickMap<Key, usize>,
    /// a counter of changes; when each one last changed; when each one's
    /// last walk began
    clock: u64,
    changed_at: Vec<u64>,
    walked_at: Vec<Option<u64>>,
    /// its last walk gave what the walk before it had given
    settled: Vec<bool>,
    /// the specialisations each one's last walk read the result of
    reads: Vec<Vec<usize>>,
    /// each one's result as it is (its spec's `ret`: read without hashing
    /// its key)
    rets: Vec<Ty>,
}

impl Infer<'_> {
    fn ensure(&mut self, k: Key) {
        if !self.specs.contains_key(&k) {
            self.specs.insert(k.clone(), Spec { params: k.1.clone(), ret: Ty::Never, ..Default::default() });
            let s = &mut self.seen;
            s.index.insert(k.clone(), self.order.len());
            s.changed_at.push(0);
            s.walked_at.push(None);
            s.settled.push(false);
            s.reads.push(Vec::new());
            s.rets.push(Ty::Never);
            self.order.push(k);
        }
    }

    /// Whether a pass leaves specialisation `at` out: its last walk gave
    /// what the one before it gave, and nothing it read has changed since
    /// (the pass that reports walks everything).
    fn skip(&self, at: usize) -> bool {
        let s = &self.seen;
        !self.report && s.settled[at] && s.walked_at[at].is_some_and(|w| s.reads[at].iter().all(|&r| s.changed_at[r] <= w))
    }

    /// One pass over every known specialisation. Returns whether anything changed.
    fn pass(&mut self) -> bool {
        if self.threads {
            return self.pass_on_threads();
        }
        let mut changed = false;
        let mut i = 0;
        while i < self.order.len() {
            let at = i;
            i += 1;
            if self.skip(at) {
                continue;
            }
            let Some((out, acc)) = self.walk_one(at) else { continue };
            changed |= self.take(at, out, acc, None, &mut Vec::new());
        }
        changed
    }

    /// [`Infer::pass`] with its walks tried on all threads, giving what it
    /// gives on one. The specialisations known when a wave begins (those
    /// the wave before it found next) are walked at once, each against the
    /// results as they were; then taken in their order. A walk reads of the
    /// others only their results, so it is walked again, in its turn, only
    /// when a result it read is no longer what it read (one taken before it
    /// in the wave changed it); else it gave what walking it in its turn
    /// gives (the types it added given ids then: see [`Shared`]).
    fn pass_on_threads(&mut self) -> bool {
        let mut changed = false;
        let mut tally = std::mem::take(&mut self.tally);
        let mut i = 0;
        let (long, slots, fields) = (LONG.with(|l| l.get()), BYTE_SLOTS.with(|b| b.borrow().clone()), BYTE_FIELDS.with(|b| b.borrow().clone()));
        // walks tried at once on all threads, against the answers as they are
        let try_walks = |this: &Self, todo: &[usize], ahead: Option<&Ahead>| {
            mimic_syntax::par::map_init(
                todo,
                || {
                    LONG.with(|l| l.set(long));
                    BYTE_SLOTS.with(|b| b.borrow_mut().clone_from(&slots));
                    BYTE_FIELDS.with(|b| b.borrow_mut().clone_from(&fields));
                    Trial::begin()
                },
                |_, _, &at| {
                    Trial::next();
                    // (whether it changed: against its own last answer, which
                    // only its own walk changes)
                    this.walk_seeing(at, ahead).map(|(out, acc)| {
                        let same = out == this.specs[&this.order[at]];
                        (out, acc, Trial::added(), same)
                    })
                },
            )
        };
        while i < self.order.len() {
            let end = self.order.len();
            // (and those left out so far that read one of them: it may change)
            let mut walking = vec![false; end - i];
            for at in i..end {
                walking[at - i] = !self.skip(at);
            }
            let todo: Vec<usize> = (i..end).filter(|&at| walking[at - i] || self.seen.reads[at].iter().any(|&r| r >= i && r < end && walking[r - i])).collect();
            let clock = std::time::Instant::now();
            tally.waves += 1;
            let tried = try_walks(self, &todo, None);
            tally.trying += clock.elapsed();
            let clock = std::time::Instant::now();
            // each walk tried, by its place in the wave; which read whose
            // result (by the one read)
            let mut slot: Vec<Option<Tried>> = (i..end).map(|_| None).collect();
            let mut readers: Vec<Vec<usize>> = Vec::new();
            let note = |readers: &mut Vec<Vec<usize>>, at: usize, t: &Option<Tried>| {
                for r in t.iter().flat_map(|t| &t.1.reading) {
                    if let Read::Known(j, _) = r {
                        if readers.len() <= *j {
                            readers.resize_with(*j + 1, Vec::new);
                        }
                        readers[*j].push(at);
                    }
                }
            };
            for (&at, t) in todo.iter().zip(tried) {
                slot[at - i] = t;
            }
            // walks that read a result a walk before them in the wave
            // changes (as tried): tried again reading those, until none
            // does (a chain of calls settles a link a round)
            let rounds_clock = std::time::Instant::now();
            let mut ahead = Ahead { start: i, rets: vec![None; end - i] };
            for _ in 0..AHEAD_ROUNDS {
                for (p, t) in slot.iter().enumerate() {
                    ahead.rets[p] = t.as_ref().filter(|t| t.2.is_none() && t.0.ret != self.seen.rets[i + p]).map(|t| t.0.ret);
                }
                let doomed: Vec<usize> = (i..end)
                    .filter(|&k| {
                        slot[k - i].as_ref().is_some_and(|t| {
                            t.1.reading.iter().any(|r| match r {
                                Read::Known(j, got) if *j >= i && *j < k => ahead.rets[j - i].unwrap_or(self.seen.rets[*j]) != *got,
                                _ => false,
                            })
                        })
                    })
                    .collect();
                if doomed.is_empty() {
                    break;
                }
                tally.rounds += 1;
                tally.ahead += doomed.len();
                for (&k, t) in doomed.iter().zip(try_walks(self, &doomed, Some(&ahead))) {
                    slot[k - i] = t;
                }
            }
            tally.rounds_time += rounds_clock.elapsed();
            for (p, t) in slot.iter().enumerate() {
                note(&mut readers, i + p, t);
            }
            // those after the one taken whose walk read a result changed
            // since (to be walked again, likely)
            let mut stale: Vec<usize> = Vec::new();
            // (the answers replaced, freed on another thread)
            let mut old = Vec::new();
            for at in i..end {
                let mine = slot[at - i].take();
                if self.skip(at) {
                    continue;
                }
                let good = mine.filter(|(_, acc, _, _)| {
                    tally.tried += 1;
                    let read = self.still(acc);
                    tally.read += usize::from(!read);
                    read
                });
                let walked = match good {
                    Some((mut out, mut acc, added, same)) => {
                        // the types it added: given ids in its turn, and
                        // its answer written with them when they are not
                        // the ones it gave them
                        if let Some(a) = added {
                            let m = a.commit_mapped();
                            tally.ids += usize::from(!m.same());
                            m.apply(&mut out, &mut acc);
                        }
                        Some((out, acc, Some(same)))
                    }
                    None => {
                        // walked again in its turn; with it, when there are
                        // a few, the walks after it that read a result that
                        // has changed, tried again at once (as it is walked
                        // against the answers as they are in its turn, it is
                        // what its walk in order gives)
                        let c = std::time::Instant::now();
                        stale.retain(|&k| k > at && slot[k - i].as_ref().is_some_and(|t| !self.still(&t.1)));
                        stale.sort_unstable();
                        stale.dedup();
                        let w = if stale.len() + 1 >= AGAIN {
                            let again: Vec<usize> = std::iter::once(at).chain(stale.drain(..)).collect();
                            tally.batches += 1;
                            let mut redone = again.iter().copied().zip(try_walks(self, &again, None));
                            let first = redone.next().and_then(|(_, t)| t);
                            for (k, t) in redone {
                                note(&mut readers, k, &t);
                                slot[k - i] = t;
                            }
                            first.map(|(mut out, mut acc, added, same)| {
                                if let Some(a) = added {
                                    a.commit_mapped().apply(&mut out, &mut acc);
                                }
                                (out, acc, Some(same))
                            })
                        } else {
                            self.walk_one(at).map(|(out, acc)| (out, acc, None))
                        };
                        tally.again += c.elapsed();
                        w
                    }
                };
                let c = std::time::Instant::now();
                let took = walked.map(|(out, acc, same)| self.take(at, out, acc, same, &mut old));
                tally.take_time += c.elapsed();
                if took == Some(true) {
                    changed = true;
                    if let Some(rs) = readers.get(at) {
                        stale.extend(rs.iter().copied().filter(|&k| k > at && k < end));
                    }
                }
            }
            tally.taking += clock.elapsed();
            if !old.is_empty() {
                // (or here, if no thread can be had)
                let _ = std::thread::Builder::new().spawn(move || drop(old));
            }
            i = end;
        }
        self.tally = tally;
        changed
    }

    /// Whether every result a walk read is still what it read.
    fn still(&self, acc: &Acc) -> bool {
        acc.reading.iter().all(|r| match r {
            Read::Known(j, t) => self.seen.rets[*j] == *t,
            Read::New(_) => true,
        })
    }

    /// What the walk made, taken in: the specialisations it found, its
    /// answer and what it read, its messages. Returns whether the answer
    /// changed (`same`: whether it is the last answer, when known); the
    /// answer it replaces goes to `old`.
    fn take(&mut self, at: usize, out: Spec, acc: Acc, same: Option<bool>, old: &mut Vec<Spec>) -> bool {
        self.seen.walked_at[at] = Some(self.seen.clock);
        for k in acc.found {
            self.ensure(k);
        }
        let mut reads: Vec<usize> = acc
            .reading
            .into_iter()
            .map(|r| match r {
                Read::Known(j, _) => j,
                Read::New(k) => self.seen.index[&k],
            })
            .collect();
        reads.sort_unstable();
        reads.dedup();
        self.seen.reads[at] = reads;
        self.errors.extend(acc.errors);
        self.ui_args.extend(acc.ui_args);
        self.colors.extend(acc.colors);
        self.float4_lets.extend(acc.float4_lets);
        let k = &self.order[at];
        let same = same.unwrap_or_else(|| out == self.specs[k]);
        if !same {
            self.seen.clock += 1;
            self.seen.changed_at[at] = self.seen.clock;
        }
        self.seen.settled[at] = same;
        self.seen.rets[at] = out.ret;
        let spec = self.specs.get_mut(k).unwrap();
        old.push(std::mem::replace(spec, out));
        !same
    }

    /// One walk of specialisation `at` (none for an extern), against the
    /// answers as they are: what it gives, and what it found, read and said.
    fn walk_one(&self, at: usize) -> Option<(Spec, Acc)> {
        self.walk_seeing(at, None)
    }

    /// [`Infer::walk_one`], reading the results of the specialisations
    /// before it in its wave as `ahead` has them, where it has one (see
    /// [`Ahead`]).
    fn walk_seeing(&self, at: usize, ahead: Option<&Ahead>) -> Option<(Spec, Acc)> {
        {
            let k = self.order[at].clone();
            // walk the Program's own AST: expression ids are node addresses
            let p = self.p;
            let FnKind::User(d) = &p.fns[k.0].kind else { return None };
            let prev = &self.specs[&k];
            let mut acc = Acc::default();
            let (module, file) = (self.p.fns[k.0].module, self.p.fns[k.0].file);
            // (a copy desugar made for a function argument, `apply·spec3`,
            // or a lambda it lifted, `apply·fn3·f`: named as the user's
            // function in messages)
            let mut fp = self.p.fn_path(k.0);
            let lambda = hidden_lambda(&self.p.fns[k.0].name);
            if let Some(last) = fp.last_mut()
                && let Some((base, _)) = last.split_once('·')
            {
                *last = base.to_string();
            }
            let path = fp.join("::");
            let mut w = Walk {
                inf: self,
                ahead: ahead.map(|a| (a, at)),
                acc: &mut acc,
                module,
                file,
                out: Spec { params: Vec::new(), ret: Ty::Never, lets: prev.lets.clone(), ..Default::default() },
                scopes: vec![IdMap::default()],
                ret: Ty::Never,
                fn_vals: IdMap::default(),
                fn_rets: d
                    .params
                    .iter()
                    .filter_map(|prm| match &prm.ty {
                        Some(Type::Fn(_, Some(rt), _)) => match ann_in(p, module, rt) {
                            Some(t @ (Ty::I64 | Ty::F64 | Ty::Bool)) => Some((prm.name.clone(), t)),
                            _ => None,
                        },
                        _ => None,
                    })
                    .collect(),
            };
            // type parameters: bound from the argument types of this specialisation
            let mut env: Vec<(String, Ty)> = Vec::new();
            if !d.type_params.is_empty() {
                let mut conflict = None;
                for (prm, arg) in d.params.iter().zip(&k.1) {
                    if let Some(t) = &prm.ty {
                        unify(p, module, t, *arg, &d.type_params, &mut env, &mut conflict);
                    }
                }
                if let Some(m) = conflict {
                    w.err(Diag::new(&C::TYPE_MISMATCH, format!("in a call of `{path}`: {m}"), d.span));
                }
                for tp in &d.type_params {
                    if !env.iter().any(|(n, _)| n == tp) {
                        env.push((tp.clone(), Ty::Dyn));
                    }
                }
            }
            // named dimensions (`[f64 × n × k]`): the sizes the arguments
            // give them, or each name's symbol where not known
            let binds: Vec<(String, u32)> = dim_binds(d, &k.1).0.into_iter().map(|(n, v)| (n.clone(), if v == 0 { dim_sym(k.0, &n) } else { v })).collect();
            // parameters (annotation coercion)
            for (prm, arg) in d.params.iter().zip(&k.1) {
                let t = match coerce_env(p, module, prm.ty.as_ref(), *arg, &env) {
                    Ok(t) => named_dims(prm.ty.as_ref(), t, &binds),
                    Err(m) => {
                        w.err(Diag::new(&C::TYPE_MISMATCH, format!("argument `{}` of `{path}`: {m}", prm.name), prm.span));
                        Ty::Dyn
                    }
                };
                let i = w.out.params.len();
                let t = as_byte_slot(t, |s| s.params.contains(&(k.0, i)));
                w.out.params.push(t);
                w.scopes[0].insert(prm.name.clone(), (id(prm), t));
            }
            let body = w.block(&d.body);
            let mut ret = body.join(w.ret);
            let gave = ret;
            // a function named where the declared result is a value: `run`
            // where `now` was meant, in `-> R { if k == 0 { run } else { now } }`.
            // A function value is not typed yet (it is dynamic), so the check
            // below would let it through and the program fail when it runs
            if let Some(rt) = &d.ret
                && !matches!(rt, Type::Fn(..))
                && !matches!(rt, Type::Named(n, _) if d.type_params.contains(n))
                && matches!(ann_env(p, module, rt, &env), Some(t) if t != Ty::Dyn)
            {
                let mut res = Vec::new();
                results_block(&d.body, &mut res);
                returns_anywhere(&d.body, &mut res);
                res.sort_by_key(|r| r.0);
                res.dedup_by_key(|r| r.0);
                for (e, span) in res {
                    if let Some(&f) = w.fn_vals.get(&e) {
                        let name = p.fns[f].name.clone();
                        w.err(Diag::new(&C::TYPE_MISMATCH, format!("`{name}` is a function, but `{path}` returns `{rt}`: call it (`{name}(…)`) or name the value meant"), span));
                    }
                }
            }
            if let Some(rt) = &d.ret
                && w.inf.report
            {
                colors_returned(&d.body, rt, &mut w.acc.colors);
            }
            if let Some(rt) = &d.ret {
                match coerce_env(p, module, Some(rt), ret, &env) {
                    Ok(t) => ret = t,
                    Err(m) => {
                        let msg = match &lambda {
                            Some((g, prm)) => {
                                let ps: Vec<String> = d.params.iter().filter_map(|q| q.ty.as_ref().map(|t| t.to_string())).collect();
                                let m = format!("this lambda gives `{}` where `{g}`'s parameter `{prm}` expects `fn({}) -> {rt}`", show(p, ret), ps.join(", "));
                                // (the declared type from here: the call of it
                                // reports nothing more)
                                if let Some(t) = ann_env(p, module, rt, &env) {
                                    ret = t;
                                }
                                m
                            }
                            None => format!("return value of `{path}`: {m}"),
                        };
                        w.err(Diag::new(&C::TYPE_MISMATCH, msg, d.span))
                    }
                }
                // `-> [i64]` (or `[f64]`) whose body gives a list of unknown
                // type (`if … { [] } else { [x] }`): the declared list, the
                // value made typed (checked) once as it is returned, so a
                // caller's `flatten`, indexing and arithmetic on it run typed
                // (`-> [bool]` too: a list of truth values grown from `[]`
                // by `push` is stored as truth values from its first one)
                if let Ty::Arr(El::Dyn, _) = ret
                    && let Some(Ty::Arr(el @ (El::I64 | El::F64 | El::Bool), _)) = ann_env(p, module, rt, &env)
                {
                    ret = Ty::Arr(el, 0);
                }
                // `-> [f64 × n × m]`: each named dimension the body's, when
                // it is that name's (its size or its symbol); a different
                // one is an error, one not known stays not known
                if let (Type::Shaped(_, dims, _), Ty::Shaped(id)) = (rt, ret)
                    && dims.len() == shape_dims(id).len()
                {
                    let mut got = shape_dims(id);
                    for (k, dm) in dims.iter().enumerate() {
                        let Dim::Name(n) = dm else { continue };
                        let Some(&(_, b)) = binds.iter().find(|(m, _)| m == n) else { continue };
                        if dims_clash(got[k], b) {
                            w.err(Diag::new(&C::TYPE_MISMATCH, format!("return value of `{path}`: expected {rt}, found {ret}: dimension {k} is {}, not `{n}` ({})", show_dim(got[k]), show_dim(b)), d.span));
                            got[k] = 0;
                        } else if got[k] != b && is_sym(b) {
                            got[k] = 0;
                        }
                    }
                    ret = shaped_ty(shape_el(id), &got);
                }
            }
            if d.ret.is_some() {
                ret = ret_kinds(ret, gave);
            }
            ret = as_byte_slot(ret, |s| s.rets.contains(&k.0));
            if let Ty::Tup(t) = ret {
                let es = tuple_elems(t);
                let r: Vec<Ty> = es.iter().enumerate().map(|(j, e)| as_byte_slot(*e, |s| s.ret_parts.contains(&(k.0, j)))).collect();
                if r != es {
                    ret = Ty::Tup(tuple_id(&r));
                }
            }
            w.out.ret = ret;
            let out = std::mem::take(&mut w.out);
            Some((out, acc))
        }
    }
}

/// What one walk found and said, taken in by [`Infer::take`].
#[derive(Default)]
struct Acc {
    /// specialisations it asked for that were not known, in that order
    found: Vec<Key>,
    /// the results it read
    reading: Vec<Read>,
    errors: Vec<FileDiag>,
    ui_args: IdMap<usize, UiArg>,
    colors: IdMap<usize, bool>,
    float4_lets: IdMap<usize, bool>,
}

/// A result a walk read: of a specialisation known (its index), or of one
/// it found (not known when it began: no result yet).
enum Read {
    /// (and the result read)
    Known(usize, Ty),
    New(Key),
}

struct Walk<'a, 'p> {
    inf: &'a Infer<'p>,
    /// the results its wave's walks before it are expected to give, and
    /// its own place (see [`Ahead`])
    ahead: Option<(&'a Ahead, usize)>,
    acc: &'a mut Acc,
    module: ModId,
    file: usize,
    out: Spec,
    /// name → (declaration id, type)
    scopes: Vec<IdMap<String, (usize, Ty)>>,
    /// join of `return` statements
    ret: Ty,
    /// expressions that name a function as a value (`run`, not `run(x)`):
    /// expression id → the function
    fn_vals: IdMap<usize, FnId>,
    /// parameters declared as functions with a number or truth value as
    /// their result (`more: fn(i64) -> bool`): a call of one has that type
    fn_rets: IdMap<String, Ty>,
}

impl Walk<'_, '_> {
    /// Whether a value of type `got` can stand where `want` is expected, or
    /// the other way round (an i64 key or value next to f64 ones is promoted
    /// as in a list); unknown types always can.
    fn compatible_with(&self, want: Ty, got: Ty) -> bool {
        matches!(want, Ty::Dyn | Ty::Never) || matches!(got, Ty::Dyn | Ty::Never) || coerce_to(self.inf.p, want, got).is_ok() || coerce_to(self.inf.p, got, want).is_ok()
    }

    /// Specialisation `k` asked for: made (when the walk is taken in) if new.
    fn ensure(&mut self, k: Key) {
        if !self.inf.specs.contains_key(&k) && !self.acc.found.contains(&k) {
            self.acc.found.push(k);
        }
    }

    /// The result of specialisation `k` (made if new), noted as read.
    fn ret_of(&mut self, k: &Key) -> Ty {
        // (a specialisation known has its index: nothing to make)
        match self.inf.seen.index.get(k) {
            Some(&i) => {
                let t = match self.ahead {
                    Some((a, at)) if i >= a.start && i < at => a.rets.get(i - a.start).copied().flatten().unwrap_or(self.inf.seen.rets[i]),
                    _ => self.inf.seen.rets[i],
                };
                self.acc.reading.push(Read::Known(i, t));
                t
            }
            None => {
                self.ensure(k.clone());
                self.acc.reading.push(Read::New(k.clone()));
                Ty::Never
            }
        }
    }

    fn err(&mut self, d: Diag) {
        if self.inf.report {
            self.acc.errors.push(FileDiag { file: self.file, diag: d });
        }
    }

    /// Indices written as numbers outside an array's known dimensions
    /// (`m[2, 0]` of a `[f64 × 2 × 2]`): an error when checking (E0217).
    fn check_dims(&mut self, ix: &[Expr], dims: &[u32]) {
        for (k, (x, d)) in ix.iter().zip(dims).enumerate() {
            if let ExprKind::Int(i) = x.kind
                && known(*d) > 0
                && (i < 0 || i >= *d as i64)
            {
                self.err(Diag::new(&C::BAD_SIZED_LIST, format!("index {i} is outside dimension {k}, which has {d}"), x.span));
            }
        }
    }

    /// Color literals `e` gives where `ann` is declared: see [`colors_meeting`].
    fn colors_at(&mut self, e: &Expr, ann: Option<&Type>) {
        if self.inf.report
            && let Some(a) = ann
        {
            colors_meeting(e, a, &mut self.acc.colors);
        }
    }

    fn lookup(&self, name: &str) -> Option<(usize, Ty)> {
        self.scopes.iter().rev().find_map(|s| s.get(name).copied())
    }

    fn block(&mut self, b: &Block) -> Ty {
        self.scopes.push(IdMap::default());
        let mut diverged = false;
        for s in &b.stmts {
            match s {
                Stmt::Let { name, ty, value, span, mutable, .. } => {
                    let mut v = self.expr(value);
                    self.colors_at(value, ty.as_ref());
                    if let Some(el) = ty.as_ref().and_then(float4) {
                        self.acc.float4_lets.insert(id(s), el == "f64");
                    }
                    // `let z: [i64] = []` (what `⍬` and `⍬[f64]` are): the
                    // empty list takes the declared list of numbers (no list
                    // to check: it has no elements), so `z` is typed
                    if is_empty_list(value)
                        && let Some(a) = ty.as_ref().and_then(|t| ann_in(self.inf.p, self.module, t))
                        && let Some(nt) = empty_branch_as(a)
                    {
                        self.out.exprs.insert(id(value), nt);
                        v = nt;
                    }
                    let mut t = match coerce_in(self.inf.p, self.module, ty.as_ref(), v) {
                        Ok(t) if ty.is_some() && let Some((m, sp)) = const_out_of_range(value, t) => {
                            self.err(Diag::new(&C::TYPE_MISMATCH, format!("`let {name}`: {m}"), sp));
                            t
                        }
                        Ok(t) => t,
                        Err(m) => {
                            // (a lambda's typed parameter is such a `let`)
                            let what = if matches!(&value.kind, ExprKind::Path(p) if p.len() == 1 && p[0].contains('·')) { format!("parameter `{name}`") } else { format!("`let {name}`") };
                            self.err(Diag::new(&C::TYPE_MISMATCH, format!("{what}: {m}"), *span));
                            Ty::Dyn
                        }
                    };
                    // mutable bindings: join with every value assigned so far
                    // (an immutable one whose earlier walk left it unknown
                    // takes this walk's type: before a callee's result was
                    // known, `if r > 0 { run_byte(r) } else { [] }` was `[?]`,
                    // and a join kept it so in every later walk)
                    let key = id(s);
                    // (the code generator's byte slots: before the join, so
                    // every pass gives the same `[u8]`)
                    if !*mutable {
                        t = as_byte_slot(t, |s| s.lets.contains(&key));
                    }
                    if let Some(prev) = self.out.lets.get(&key)
                        && (*mutable || !matches!(prev, Ty::Dyn | Ty::Arr(El::Dyn, _)))
                    {
                        // (bytes the slots gave a variable an indexed
                        // assignment made a list of i64: converted where it
                        // is bound, `slot_store_widens`)
                        t = if *mutable && matches!((t, prev), (Ty::Arr(El::U8, _), Ty::Arr(El::I64, _))) && slot_widened(key) { *prev } else { t.join(*prev) };
                    }
                    self.out.lets.insert(key, t);
                    self.scopes.last_mut().unwrap().insert(name.clone(), (key, t));
                }
                Stmt::Assign { name, index, value, span } => {
                    let v = self.expr(value);
                    // a color given to a variable declared as four floats
                    if index.is_none()
                        && self.inf.report
                        && let Some((key, _)) = self.lookup(name)
                        && let Some(&wide) = self.acc.float4_lets.get(&key).or_else(|| self.inf.float4_lets.get(&key))
                    {
                        color_results(value, wide, &mut self.acc.colors);
                    }
                    let it = index.as_ref().map(|i| self.expr(i));
                    if let Some((key, cur)) = self.lookup(name) {
                        let nt = match index {
                            // (a list the slots made bytes given a list of
                            // i64, `m = push(m, 300)`: a list of i64, as the
                            // program meant, not one of unknown kind)
                            None if matches!((cur, v), (Ty::Arr(El::U8, _), Ty::Arr(El::I64, _))) && slot_widened(key) => Ty::Arr(El::I64, 0),
                            None => cur.join(v),
                            // `m[k] = v` on a typed map: the key and the value
                            // of its types (or one they become)
                            Some(i) if let Ty::Map(id) = cur => {
                                let (mk, mv) = map_kv(id);
                                let kt = it.unwrap_or(Ty::Dyn);
                                if !self.compatible_with(mk, kt) {
                                    self.err(Diag::new(&C::TYPE_MISMATCH, format!("a key of `{name}`: expected {}, found {}", show(self.inf.p, mk), show(self.inf.p, kt)), i.span));
                                    cur
                                } else if !self.compatible_with(mv, v) {
                                    self.err(Diag::new(&C::TYPE_MISMATCH, format!("a value of `{name}`: expected {}, found {}", show(self.inf.p, mv), show(self.inf.p, v)), *span));
                                    cur
                                } else {
                                    map_ty(mk.join(kt), mv.join(v))
                                }
                            }
                            // a list the slots made bytes, written what is not
                            // proven a byte: a list of i64, as the program meant
                            Some(_) if matches!(cur, Ty::Arr(El::U8, _)) && slot_store_widens(key, s, value, v) => Ty::Arr(El::I64, 0),
                            // `xs[is] = vs` (or one value for them all): a scatter
                            Some(_) if it.is_some_and(is_index_list) && matches!(cur, Ty::Arr(e, _) if e != El::Char) => {
                                let Ty::Arr(e, _) = cur else { unreachable!() };
                                match v {
                                    Ty::Never => cur,
                                    s if Ty::of_el(e) == s => cur,
                                    Ty::Arr(ve, _) if ve == e || (e == El::U8 && ve == El::I64) => cur,
                                    _ => Ty::Arr(El::Dyn, 0),
                                }
                            }
                            // element store: an f64 into an int array promotes it
                            Some(_) => match (cur, v) {
                                // a variable whose type is not known yet (the
                                // result of a call to the function being
                                // typed, `let mut c = p` after `let (p, r) =
                                // find(…)`): known in a later pass, not made
                                // dynamic for good now
                                (Ty::Never, _) => Ty::Never,
                                (Ty::Arr(e, _), s) if Ty::of_el(e) == s || s == Ty::Never => cur,
                                (Ty::Arr(El::I64 | El::Bool, _), Ty::F64) => Ty::Arr(El::Dyn, 0),
                                (Ty::Arr(_, _), _) => Ty::Arr(El::Dyn, 0),
                                _ => Ty::Dyn,
                            },
                        };
                        if nt != cur {
                            self.out.lets.insert(key, nt);
                            for s in self.scopes.iter_mut().rev() {
                                if let Some(e) = s.get_mut(name.as_str()) {
                                    e.1 = nt;
                                    break;
                                }
                            }
                        }
                    }
                }
                Stmt::Expr(e) => {
                    self.expr(e);
                }
                Stmt::Return(e, _) => {
                    let t = match e {
                        Some(e) => self.expr(e),
                        None => Ty::Unit,
                    };
                    self.ret = self.ret.join(t);
                    diverged = true;
                }
                // a loop: its body walked twice, so a variable an assignment
                // in it widens is seen widened at the top as well (the
                // function is typed until nothing changes anyway)
                Stmt::While { cond, body, .. } => {
                    for _ in 0..2 {
                        self.expr(cond);
                        self.block(body);
                    }
                }
                Stmt::Break(_) => {}
                Stmt::LetTuple { names, value, span } => {
                    let vt = self.expr(value);
                    let elems = match vt {
                        Ty::Tup(id) => {
                            let e = tuple_elems(id);
                            if e.len() != names.len() {
                                self.err(Diag::new(&C::TUPLE_ARITY, format!("this tuple has {} elements, but {} names are bound", e.len(), names.len()), *span));
                            }
                            e
                        }
                        Ty::Dyn | Ty::Never => vec![vt; names.len()],
                        other => {
                            self.err(Diag::new(&C::TUPLE_ARITY, format!("`let (…) =` needs a tuple, found {}", show(self.inf.p, other)), *span));
                            vec![Ty::Dyn; names.len()]
                        }
                    };
                    for (i, n) in names.iter().enumerate() {
                        let t = elems.get(i).copied().unwrap_or(Ty::Dyn);
                        self.out.tuple_lets.insert((id(s), i), t);
                        if n != "_" {
                            self.scopes.last_mut().unwrap().insert(n.clone(), (id(s) + 1 + i, t));
                        }
                    }
                }
                Stmt::LetElse { name, ty, value, els, span } => {
                    let vt = self.expr(value);
                    // the unwrapped value: the first type argument of Option[T] / Result[T, E]
                    let mut inner = Ty::Dyn;
                    if let Ty::Obj(t) = vt {
                        let tn = &self.inf.p.types[obj_tid(t)].name;
                        if tn != "Option" && tn != "Result" {
                            self.err(Diag::new(&C::LET_ELSE_TYPE, format!("`let … else` needs an Option or Result, found `{tn}`"), *span));
                        } else if let Some(a) = obj_args(t).first().copied().filter(|a| *a != Ty::Never) {
                            inner = a;
                        }
                    }
                    self.block(els);
                    let t = match coerce_in(self.inf.p, self.module, ty.as_ref(), inner) {
                        Ok(t) => t,
                        Err(m) => {
                            self.err(Diag::new(&C::TYPE_MISMATCH, format!("`let {name}`: {m}"), *span));
                            Ty::Dyn
                        }
                    };
                    self.out.lets.insert(id(s), t);
                    self.scopes.last_mut().unwrap().insert(name.clone(), (id(s), t));
                }
            }
        }
        let t = match &b.tail {
            Some(e) => self.expr(e),
            None if diverged => Ty::Never,
            None => Ty::Unit,
        };
        self.scopes.pop();
        t
    }

    /// Check argument types against the callee's annotations here, so errors
    /// point at the argument (with the parameter as a secondary label).
    /// Mismatched arguments become `Dyn` so the callee is not blamed again.
    fn check_args_at_call(&mut self, call: &Expr, path: &[String], f: FnId, args: &[Expr], argt: &mut [Ty]) {
        let p = self.inf.p;
        // a function argument must take as many arguments as the parameter's
        // function type says (a lambda, a named function or a constructor)
        let fn_params: Vec<(usize, &str, &Type)> = match &p.fns[f].kind {
            FnKind::User(d) => d.params.iter().enumerate().filter_map(|(i, prm)| prm.ty.as_ref().map(|t| (i, prm.name.as_str(), t))).collect(),
            FnKind::Extern { decl, .. } => decl.params.iter().enumerate().map(|(i, (n, t))| (i, n.as_str(), t)).collect(),
        };
        for (i, name, t) in fn_params {
            let (Type::Fn(want, ..), Some(a)) = (t, args.get(i)) else { continue };
            if !(a.span.start >= call.span.start && a.span.end <= call.span.end) {
                continue;
            }
            let module = self.module;
            let got = match &a.kind {
                ExprKind::Lambda { params, .. } => Some(params.len()),
                ExprKind::Path(path) if path.len() > 1 || self.lookup(&path[0]).is_none() => match p.lookup(module, path) {
                    Some(Resolved::Fn(g)) => Some(p.fns[g].arity()),
                    _ => None,
                },
                _ => None,
            };
            if let Some(got) = got
                && got != want.len()
            {
                let what = if matches!(&a.kind, ExprKind::Lambda { params, .. } if params.first().is_some_and(|p| p.starts_with("ctor·"))) {
                    "this constructor has"
                } else {
                    "this function takes"
                };
                self.err(Diag::new(
                    &C::TYPE_MISMATCH,
                    format!("argument `{name}` of `{}`: a function of {} argument(s) is expected, but {what} {got}", path.join("::"), want.len()),
                    a.span,
                ));
                if let Some(t) = argt.get_mut(i) {
                    *t = Ty::Dyn;
                }
            }
        }
        // the standard library's own functions: their parameters' types too
        // (`to_float(5)` is an error, not a crash when it runs)
        if let FnKind::Extern { decl, .. } = &p.fns[f].kind
            && decl.intrinsic
        {
            let module = p.fns[f].module;
            for (i, (pname, pt)) in decl.params.iter().enumerate() {
                let (Some(a), Some(t)) = (args.get(i), argt.get(i).copied()) else { break };
                let here = a.span.start >= call.span.start && a.span.end <= call.span.end;
                if !here || matches!(t, Ty::Never | Ty::Dyn) {
                    continue;
                }
                // `math::exp(z)`, `math::sqrt(z)` of a complex number
                if t.is_complex() && p.mods[module].name == "math" && matches!(decl.name.as_str(), "exp" | "sqrt") {
                    continue;
                }
                // `math::re`, `im`, `conj`, `abs` and `arg` take one number
                // (in the program's own code: the standard library's generic helpers
                // have branches typed for kinds they never take)
                if p.mods[module].name == "math" && matches!(decl.name.as_str(), "re" | "im" | "conj" | "abs" | "arg") && !(t.is_scalar() && t != Ty::Char) && p.mods[self.module].package != "std" {
                    self.err(Diag::new(&C::TYPE_MISMATCH, format!("argument `{pname}` of `{}`: expected a number, found {t}", path.join("::")), a.span).help("for each element of a list: `zs ¨ (z => math::abs(z))`"));
                    argt[i] = Ty::Dyn;
                    continue;
                }
                self.colors_at(a, Some(pt));
                if let Err(m) = coerce_in(p, module, Some(pt), t) {
                    self.err(Diag::new(&C::TYPE_MISMATCH, format!("argument `{pname}` of `{}`: {m}", path.join("::")), a.span));
                    argt[i] = Ty::Dyn;
                }
            }
            return;
        }
        let FnKind::User(d) = &p.fns[f].kind else { return };
        let (module, file) = (p.fns[f].module, p.fns[f].file);
        for (i, prm) in d.params.iter().enumerate() {
            let (Some(a), Some(t)) = (args.get(i), argt.get(i).copied()) else { break };
            self.colors_at(a, prm.ty.as_ref());
            // defaults filled in by `normalize` live in the callee's file
            let here = a.span.start >= call.span.start && a.span.end <= call.span.end;
            if prm.ty.is_none() || !here || matches!(t, Ty::Never) {
                continue;
            }
            // `ui::`'s colors given as text, its sizes as numbers
            if let Some(how) = ui_arg(p, f, &prm.name, prm.ty.as_ref(), t) {
                if self.inf.report {
                    self.acc.ui_args.insert(id(a), how);
                    // (an error since 0.4.8, a warning in 0.4.7: the
                    // owner's decision of 2026-12-26)
                    if matches!(how, UiArg::TextColor(_)) && p.mods[self.module].package != "std" {
                        let mut d = Diag::new(&C::TYPE_MISMATCH, format!("argument `{}` of `{}`: a color is `[u8 × 4]`, written `#rrggbb` (or `color::hex(text)`), not text", prm.name, path.join("::")), a.span)
                            .note("colors became `[u8 × 4]` in 0.4.7; text was read as a color when the program ran, with a warning, until 0.4.8");
                        if let ExprKind::Str(t) = &a.kind
                            && t.starts_with('#')
                        {
                            d = d.help(format!("write `{t}`, without the quotes"));
                        } else {
                            d = d.help("write a color literal (`#ff0000`), or `color::hex(text)` for a color known only when running");
                        }
                        self.err(d);
                        argt[i] = Ty::Dyn;
                        continue;
                    }
                }
                argt[i] = coerce_in(p, module, prm.ty.as_ref(), Ty::Dyn).unwrap_or(Ty::Dyn);
                continue;
            }
            match coerce_in(p, module, prm.ty.as_ref(), t) {
                Err(m) => {
                    let d = Diag::new(&C::TYPE_MISMATCH, format!("argument `{}` of `{}`: {m}", prm.name, path.join("::")), a.span)
                        .label_in(file, prm.span, "parameter declared here");
                    self.err(d);
                    argt[i] = Ty::Dyn;
                }
                Ok(pt) => {
                    if let Some((m, at)) = const_out_of_range(a, pt) {
                        let d = Diag::new(&C::TYPE_MISMATCH, format!("argument `{}` of `{}`: {m}", prm.name, path.join("::")), at).label_in(file, prm.span, "parameter declared here");
                        self.err(d);
                    }
                }
            }
        }
        // the same name for two dimensions whose sizes are known and differ
        if let (_, Some((i, m))) = dim_binds(d, argt)
            && let Some(a) = args.get(i)
            && a.span.start >= call.span.start
            && a.span.end <= call.span.end
        {
            self.err(Diag::new(&C::BAD_SIZED_LIST, format!("in a call of `{}`, {m}", path.join("::")), a.span).label_in(file, d.params[i].span, "parameter declared here"));
            argt[i] = Ty::Dyn;
        }
    }

    fn call_user(&mut self, at: usize, fid: FnId, args: Vec<Ty>) -> Ty {
        // the sizes (or the caller's names) the callee's named dimensions take
        let binds = match &self.inf.p.fns[fid].kind {
            FnKind::User(d) => dim_binds(d, &args).0,
            _ => Vec::new(),
        };
        if self.inf.p.fns[fid].is_extern() {
            let FnKind::Extern { decl, .. } = &self.inf.p.fns[fid].kind else { unreachable!() };
            if decl.intrinsic {
                let m = self.inf.p.fns[fid].module;
                // put(xs, i, x) and sort(xs) on a list of numbers give that
                // kind of list back, of the same length
                // linalg's kernels on a list of rows give lists of rows of
                // f64 (or a vector of f64), typed, not the generic way
                if self.inf.p.mods[m].name == "linalg"
                    && self.inf.p.mods[m].package == "std"
                    && let Some(t) = linalg_ty(decl.name.as_str(), &args)
                {
                    return t;
                }
                if self.inf.p.mods[m].name == "prelude" {
                    match (decl.name.as_str(), args.as_slice()) {
                        // not known yet (inference has not reached it): wait,
                        // so an early guess does not stick to the result
                        ("put" | "sort" | "concat", a) if a.contains(&Ty::Never) => return Ty::Never,
                        // concat of two lists of one kind of number: that
                        // kind of list (the runtime copies them as they are)
                        ("concat", [Ty::Arr(e1 @ (El::I64 | El::F64 | El::Bool | El::U8), _), Ty::Arr(e2, _)]) if e1 == e2 => return Ty::Arr(*e1, 0),
                        // (the code generator's: one of bytes and one of i64
                        // whose numbers it proved bytes, `ByteSlots::concats`)
                        ("concat", [Ty::Arr(El::U8, _), Ty::Arr(El::I64, _)] | [Ty::Arr(El::I64, _), Ty::Arr(El::U8, _)]) if BYTE_SLOTS.with(|b| b.borrow().as_ref().is_some_and(|s| s.concats.contains(&at))) => return Ty::Arr(El::U8, 0),
                        // and of two lists of the same kind of rows
                        ("concat", [Ty::Arr(e1 @ El::Rows(_), _), Ty::Arr(e2, _)]) if e1 == e2 => return Ty::Arr(*e1, 0),
                        // concat(a, b, axis: k) of two lists of the same kind of
                        // rows: that kind (each pair of rows joined)
                        ("__concat_axis", [Ty::Arr(e1 @ El::Rows(_), _), Ty::Arr(e2, _), _]) if e1 == e2 => return Ty::Arr(*e1, 0),
                        // `m[i, j] = x` and `m[i] = row` of an array of rank 2 or
                        // more: the same array (a number of its kind, or a row
                        // of them, stored)
                        ("put", [a @ Ty::Shaped(id), k, x])
                            if matches!(k, Ty::I64 | Ty::Tup(_))
                                && matches!(x, Ty::I64 | Ty::F64 | Ty::Bool | Ty::Arr(..) | Ty::Shaped(..))
                                && {
                                    let el = shape_el(*id);
                                    match x {
                                        Ty::Arr(e, _) => *e == el || (el == El::F64 && *e == El::I64),
                                        Ty::Shaped(j) => shape_el(*j) == el || (el == El::F64 && shape_el(*j) == El::I64),
                                        x => *x == Ty::of_el(el) || (el == El::F64 && *x == Ty::I64),
                                    }
                                } =>
                        {
                            return *a;
                        }
                        // concat of two of the same kind and rank: rows under rows
                        ("concat", [Ty::Shaped(i), Ty::Shaped(j)]) if shape_el(*i) == shape_el(*j) && shape_dims(*i).len() == shape_dims(*j).len() => {
                            let mut d = join_dims(&shape_dims(*i), &shape_dims(*j));
                            d[0] = 0;
                            return shaped_ty(shape_el(*i), &d);
                        }
                        ("put", [a @ Ty::Arr(el @ (El::I64 | El::F64 | El::Bool), _), Ty::I64 | Ty::Bool, x])
                            if *x == Ty::of_el(*el) || (*el == El::F64 && *x == Ty::I64) =>
                        {
                            return *a;
                        }
                        // a number into a list of bytes: still bytes (one
                        // outside 0 … 255 stops the program where it is stored)
                        ("put", [a @ Ty::Arr(El::U8, _), Ty::I64 | Ty::Bool, Ty::I64 | Ty::Bool | Ty::Int(Ik::U8)]) => return *a,
                        // a whole number into a list of a sized type: that list (converted
                        // where it is stored, one the type cannot hold stopping the program)
                        ("put", [a @ Ty::Arr(El::I32 | El::Int(_), _), Ty::I64 | Ty::Bool | Ty::I32 | Ty::Int(_), v]) if v.is_int() || *v == Ty::Bool => return *a,
                        // a number into a list of f32: that list (rounded where stored)
                        ("put", [a @ Ty::Arr(El::F32, _), Ty::I64 | Ty::Bool, v]) if v.is_int() || matches!(v, Ty::F32 | Ty::F64) => return *a,
                        ("sort", [a @ Ty::Arr(El::I64 | El::F64, _)]) => return *a,
                        // a typed map: its keys, its values, itself back
                        ("keys", [Ty::Map(id)]) => return list_of(map_kv(*id).0),
                        ("values", [Ty::Map(id)]) => return list_of(map_kv(*id).1),
                        ("has", [Ty::Map(_), _]) => return Ty::Bool,
                        ("put", [Ty::Map(id), k, v]) => {
                            let (mk, mv) = map_kv(*id);
                            return map_ty(mk.join(*k), mv.join(*v));
                        }
                        ("remove", [m @ Ty::Map(_), _]) => return *m,
                        // map_of(keys, values) of two lists of known types:
                        // a map of those types (`{ m[k] with … }` then needs
                        // no `let` with a type)
                        ("map_of", a) if a.contains(&Ty::Never) => return Ty::Never,
                        ("map_of", [Ty::Arr(ek, _), Ty::Arr(ev, _)]) if *ek != El::Dyn && *ev != El::Dyn => return map_ty(Ty::of_el(*ek), Ty::of_el(*ev)),
                        _ => {}
                    }
                }
                // complex numbers (0.4.6): `math::exp` and `math::sqrt` of one
                // are one of the same type; `math::conj` and `math::abs` keep
                // a real number's type
                if self.inf.p.mods[m].name == "math" && self.inf.p.mods[m].package == "std" {
                    let a = args.first().copied().unwrap_or(Ty::Dyn);
                    match decl.name.as_str() {
                        _ if a == Ty::Never => return Ty::Never,
                        "exp" | "sqrt" | "conj" if a.is_complex() => return a,
                        "re" | "im" | "arg" => return Ty::F64,
                        "abs" if a.is_complex() => return Ty::F64,
                        "abs" | "conj" if matches!(a, Ty::I64 | Ty::F64 | Ty::F32 | Ty::I32 | Ty::Int(_)) => return a,
                        "abs" if a == Ty::Bool => return Ty::I64,
                        "complex" => return Ty::C128,
                        _ => {}
                    }
                }
                // panic and os::exit never return: they take no part in the
                // type of a match or an if (`Ok(b) => b, Err(e) => panic(…)`
                // is the type of b, not dynamic)
                let module = &self.inf.p.mods[m].name;
                if (module == "prelude" && decl.name == "panic") || (module == "os" && decl.name == "exit") {
                    return Ty::Never;
                }
                return match &decl.ret {
                    None => Ty::Unit,
                    Some(t) => ann_in(self.inf.p, m, t).unwrap_or(Ty::Dyn),
                };
            }
            return ctype_ty(decl.ret.as_ref());
        }
        if args.contains(&Ty::Never) {
            return Ty::Never; // argument types not known yet
        }
        // a list of unknown type (`[]`, a `flatten`, a value of unknown type)
        // for a parameter declared a typed list (`xs: [i64]`): the function
        // is compiled for the declared type, and this call converts the list
        // (before, the declaration was only checked: the function ran on
        // the generic path for that call)
        let mut args = args;
        if let FnKind::User(d) = &self.inf.p.fns[fid].kind {
            let m = self.inf.p.fns[fid].module;
            for (i, prm) in d.params.iter().enumerate() {
                if i < args.len()
                    && matches!(args[i], Ty::Dyn | Ty::Arr(El::Dyn, _) | Ty::Shaped(..))
                    && let Some(t) = prm.ty.as_ref().and_then(|t| ann_in(self.inf.p, m, t)).map(regs_only)
                    && matches!(t, Ty::Arr(El::I64 | El::F64 | El::Bool, 0))
                {
                    args[i] = t;
                    self.out.converts.insert((at, i));
                }
                // an array of rank 2 or more of unknown type, or of other
                // elements (integers for `[f64 × _ × _]`): converted and
                // checked by this call, the callee compiled for the declaration
                if i < args.len()
                    && matches!(args[i], Ty::Dyn | Ty::Shaped(..))
                    && let Some(t @ Ty::Shaped(want)) = prm.ty.as_ref().and_then(|t| ann_in(self.inf.p, m, t))
                    && !matches!(args[i], Ty::Shaped(e) if shape_el(e) == shape_el(want))
                {
                    args[i] = match args[i] {
                        Ty::Shaped(d) => refine(t, shaped_ty(shape_el(want), &shape_dims(d))),
                        _ => t,
                    };
                    self.out.converts.insert((at, i));
                }
                // bytes or sized whole numbers for `[i64]` or `[f64]`
                // (widened), whole numbers for `[u8]` (each checked): the
                // callee compiled for the declaration, the list converted
                // by this call
                // (a parameter the code generator stores as bytes is one:
                // bytes handed to it are not converted)
                if i < args.len()
                    && let Some(t) = prm.ty.as_ref().and_then(|t| ann_in(self.inf.p, m, t)).map(regs_only)
                    && let t = as_byte_slot(t, |s| s.params.contains(&(fid, i)))
                    && matches!(
                        (t, args[i]),
                        (Ty::Arr(El::I64 | El::F64, 0), Ty::Arr(El::U8 | El::I32 | El::Int(_), _)) | (Ty::Arr(El::U8, 0), Ty::Arr(El::I64 | El::Bool | El::I32 | El::Int(_), _))
                    )
                {
                    args[i] = t;
                    self.out.converts.insert((at, i));
                }
                // integers for a sized list of floats longer than registers
                // hold (`b: [f64 × 81]`): made floats by this call, as a
                // shorter one's are where it is bound
                if i < args.len()
                    && matches!(args[i], Ty::Arr(El::I64 | El::Bool, _))
                    && long_floats(prm.ty.as_ref())
                {
                    args[i] = Ty::Arr(El::F64, 0);
                    self.out.converts.insert((at, i));
                }
            }
        }
        // (a function is not specialised on a length longer than MAX_FIXED:
        // that length was checked against the parameter's at the call)
        // (nor on the names of the caller's dimensions: the callee's are its own)
        let k: Key = (fid, args.into_iter().map(regs_only).map(unnamed).collect());
        self.out.calls.insert(at, k.clone());
        rename_dims(self.ret_of(&k), fid, &binds)
    }

    /// A lambda applied to arguments of types `args`. The enclosing scopes stay
    /// visible: captured variables keep their types (codegen unboxes them to
    /// the same types inside the closure).
    fn lambda(&mut self, e: &Expr, args: Vec<Ty>) -> Ty {
        let ExprKind::Lambda { params, body } = &e.kind else { return Ty::Dyn };
        let mut scope = IdMap::default();
        for (i, p) in params.iter().enumerate() {
            scope.insert(p.clone(), (id(e) + i, args.get(i).copied().unwrap_or(Ty::Dyn)));
        }
        self.scopes.push(scope);
        let r = self.expr(body);
        self.scopes.pop();
        let pts: Vec<Ty> = (0..params.len()).map(|i| args.get(i).copied().unwrap_or(Ty::Dyn)).collect();
        self.out.lambdas.insert(id(e), (pts, r));
        self.out.exprs.insert(id(e), r);
        r
    }

    /// `push(xs, x)` with the prelude's `push`, xs a list of i64 or f64 and
    /// x a number of the same kind, or xs a list of text and x text: that
    /// list, of any length. A byte onto bytes (a `u8`, a truth value, a
    /// number written in the program from 0 to 255 or one masked to a byte,
    /// `x & 255`): bytes. (Not any other number onto bytes: one that is not
    /// a byte makes a list of i64.)
    fn push_of_numbers(&self, f: FnId, argt: &[Ty], args: &[Expr], at: usize) -> Option<Ty> {
        let p = self.inf.p;
        let m = &p.mods[p.fns[f].module];
        if p.fns[f].name != "push" || m.name != "prelude" || m.package != "std" || argt.len() != 2 {
            return None;
        }
        let byte_lit = args.get(1).is_some_and(byte_valued);
        match (argt[0], argt[1]) {
            (Ty::Arr(El::I64, _), Ty::I64) => Some(Ty::Arr(El::I64, 0)),
            (Ty::Arr(El::U8, _), Ty::Int(Ik::U8) | Ty::Bool) => Some(Ty::Arr(El::U8, 0)),
            (Ty::Arr(El::U8, _), Ty::I64) if byte_lit => Some(Ty::Arr(El::U8, 0)),
            // (a number the code generator proved a byte: `ByteSlots::concats`)
            (Ty::Arr(El::U8, _), Ty::I64) if BYTE_SLOTS.with(|b| b.borrow().as_ref().is_some_and(|s| s.concats.contains(&at))) => Some(Ty::Arr(El::U8, 0)),
            (Ty::Arr(El::F64, _), Ty::F64) => Some(Ty::Arr(El::F64, 0)),
            (Ty::Arr(El::Str, 0), Ty::Arr(El::Char, 0)) => Some(Ty::Arr(El::Str, 0)),
            // a row onto a list of such rows (of any lengths): still one
            (Ty::Arr(El::Rows(r), _), Ty::Arr(e, _)) if rows_of(r) == Ty::Arr(e, 0) => Some(Ty::Arr(El::Rows(r), 0)),
            (Ty::Arr(El::Rows(_), _), Ty::Never) => Some(Ty::Never),
            // and a record onto a list of records of its type
            (Ty::Arr(El::Obj(t), _), Ty::Obj(u)) if t == u => Some(Ty::Arr(El::Obj(t), 0)),
            (Ty::Arr(El::Obj(_), _), Ty::Never) => Some(Ty::Never),
            // the number not known yet (a call whose result a later pass
            // finds): not known yet either, rather than a list of anything,
            // which would settle a loop's state as dynamic for good
            (Ty::Arr(El::I64 | El::F64, _), Ty::Never) | (Ty::Never, _) => Some(Ty::Never),
            _ => None,
        }
    }

    /// `flatten(xs ¨ (x => …))` with the prelude's `flatten`, the lambda's
    /// result (already typed) a list of i64, f64 or bytes, of texts, of
    /// records or of lists of a known type: that element type.
    fn flatten_of_lists(&self, f: FnId, args: &[Expr]) -> Option<El> {
        let p = self.inf.p;
        let m = &p.mods[p.fns[f].module];
        if p.fns[f].name != "flatten" || m.name != "prelude" || m.package != "std" || args.len() != 1 {
            return None;
        }
        let ExprKind::Prim { prim: Prim::Each, args: each } = &args[0].kind else { return None };
        let lam = each.get(1).filter(|x| matches!(x.kind, ExprKind::Lambda { .. }))?;
        match self.out.lambdas.get(&id(lam))?.1 {
            Ty::Arr(el @ (El::I64 | El::F64 | El::U8 | El::Str | El::Obj(_) | El::Rows(_)), _) => Some(el),
            _ => None,
        }
    }

    /// `f` used as a value: its dynamic specialisation must exist.
    fn fn_value(&mut self, f: FnId) {
        if !self.inf.p.fns[f].is_extern() {
            let n = self.inf.p.fns[f].arity();
            self.ensure((f, vec![Ty::Dyn; n]));
        }
    }

    /// A literal (or a negated one) given the type `t` (see literal_as).
    fn retype_literal(&mut self, e: &Expr, t: Ty) {
        self.out.exprs.insert(id(e), t);
        if let ExprKind::Unary { expr, .. } = &e.kind {
            self.out.exprs.insert(id(expr.as_ref()), t);
        }
    }

    fn expr(&mut self, e: &Expr) -> Ty {
        let t = self.expr_inner(e);
        self.out.exprs.insert(id(e), t);
        t
    }

    fn expr_inner(&mut self, e: &Expr) -> Ty {
        match &e.kind {
            ExprKind::TypeArg(_) => Ty::Dyn, // a schema handle
            ExprKind::Int(_) => Ty::I64,
            ExprKind::Float(_) => Ty::F64,
            ExprKind::Bool(_) => Ty::Bool,
            ExprKind::Str(_) => Ty::Arr(El::Char, 0),
            ExprKind::Array(xs) => {
                let mut el = Ty::Never;
                let mut empties = Vec::new();
                // (rows written out as numbers, `[[1 2] [3]]`, stay of
                // unknown type when their lengths differ, as before: such a
                // literal handed to a `[[f64]]` is converted where it goes,
                // which a list of lists of i64 is not)
                let written = xs.iter().all(|x| matches!(&x.kind, ExprKind::Array(r) if r.iter().all(is_literal)));
                for x in xs {
                    let t = self.expr(x);
                    // a row that is `[]` takes the other rows' type (below)
                    if !written && is_empty_list(x) && matches!(t, Ty::Arr(El::Dyn, _)) {
                        empties.push(x);
                        continue;
                    }
                    el = match (el, t) {
                        (Ty::Never, t) => t,
                        (a, b) if a == b => a,
                        (a, b) if a.is_scalar() && b.is_scalar() => num_join(a, false, b, false),
                        // rows of one kind of element and different lengths
                        // (`[[1 2 3] [4]]`, `[⍳ 3, ⍳ 5]`): a list of lists of
                        // that kind, not a list of unknown type
                        (Ty::Arr(a, _), Ty::Arr(b, _)) if a == b && a != El::Dyn && !written => Ty::Arr(a, 0),
                        _ => Ty::Dyn,
                    };
                }
                // `[]` rows next to rows of numbers (`[[7 8] [] [9]]`): empty
                // lists of those numbers; else, as before, a list of unknown
                // type
                if !empties.is_empty() {
                    let lone = empties.len() == xs.len();
                    match empty_branch_as(el) {
                        Some(nt) => {
                            for x in empties {
                                self.out.exprs.insert(id(x), nt);
                            }
                            el = nt;
                        }
                        None if lone => el = Ty::Arr(El::Dyn, 0),
                        None if el == Ty::Never => {}
                        None => el = Ty::Dyn,
                    }
                }
                match el {
                    // (the code generator's: numbers proven bytes, handed to
                    // a byte slot, `ByteSlots::literals`)
                    Ty::I64 if BYTE_SLOTS.with(|b| b.borrow().as_ref().is_some_and(|s| s.literals.contains(&id(e)))) => Ty::Arr(El::U8, 0),
                    // `[]` has no element type of its own: it fits any list
                    Ty::Never if xs.is_empty() => Ty::Arr(El::Dyn, 0),
                    Ty::Never => Ty::Never,
                    t => Ty::Arr(t.el(), fixed_len(t.el(), xs.len())), // numbers, strings and records; anything else is dynamic
                }
            }
            ExprKind::Path(path) => match self.lookup(&path[0]) {
                Some((_, t)) if path.len() == 1 => t,
                _ => match self.inf.p.lookup(self.module, path) {
                    // `None`: the type arguments are not known yet
                    Some(Resolved::Variant(t, _)) => obj(t, &vec![Ty::Never; self.inf.p.types[t].decl.params.len()]),
                    Some(Resolved::Fn(f)) => {
                        self.fn_value(f);
                        self.fn_vals.insert(id(e), f);
                        Ty::Dyn
                    }
                    _ => Ty::Dyn,
                },
            },
            ExprKind::OpRef(_) => Ty::Dyn,
            ExprKind::Arms { .. } => Ty::Dyn, // lifted after parsing
            // `["ada": 1815]`: a map of the keys' and values' types
            ExprKind::Map(kvs) => {
                let (mut kt, mut vt) = (Ty::Never, Ty::Never);
                for (k, v) in kvs {
                    kt = kt.join(self.expr(k));
                    vt = vt.join(self.expr(v));
                }
                if kvs.is_empty() { Ty::Dyn } else { map_ty(kt, vt) }
            }
            ExprKind::Call { callee, args } => {
                let mut argt: Vec<Ty> = args.iter().map(|a| self.expr(a)).collect();
                match &callee.kind {
                    ExprKind::Lambda { .. } => self.lambda(callee, argt.clone()),
                    // a function value in a variable: its result is dynamic
                    // (a parameter declared `fn(…) -> bool`: its result's type)
                    ExprKind::Path(path) if path.len() == 1 && self.lookup(&path[0]).is_some() => self.fn_rets.get(&path[0]).copied().unwrap_or(Ty::Dyn),
                    ExprKind::Path(path) => match self.inf.p.lookup(self.module, path) {
                        Some(Resolved::Fn(f)) => {
                            // an intrinsic with type parameters: `json::decode[User](…)`
                            if let FnKind::Extern { decl, .. } = &self.inf.p.fns[f].kind
                                && !decl.type_params.is_empty()
                            {
                                let p = self.inf.p;
                                let m = p.fns[f].module;
                                let explicit: Vec<Ty> = args
                                    .iter()
                                    .filter_map(|a| match &a.kind {
                                        ExprKind::TypeArg(t) => Some(ann_in(p, self.module, t).unwrap_or(Ty::Dyn)),
                                        _ => None,
                                    })
                                    .collect();
                                let mut env: Vec<(String, Ty)> = Vec::new();
                                if explicit.is_empty() {
                                    // `chan::send(tx, v)`: bound from the arguments, like any generic call
                                    let mut conflict = None;
                                    let vals = args.iter().zip(&argt).filter(|(a, _)| !matches!(a.kind, ExprKind::TypeArg(_)));
                                    for ((_, pt), (_, at)) in decl.params.iter().zip(vals) {
                                        unify(p, m, pt, *at, &decl.type_params, &mut env, &mut conflict);
                                    }
                                    if let Some(msg) = conflict {
                                        self.err(Diag::new(&C::TYPE_MISMATCH, format!("in a call of `{}`: {msg}", path.join("::")), e.span));
                                    }
                                } else {
                                    env = decl.type_params.iter().cloned().zip(explicit).collect();
                                }
                                // the arguments must fit the parameters (with T bound)
                                let vals: Vec<(&Expr, Ty)> =
                                    args.iter().zip(argt.iter().copied()).filter(|(a, _)| !matches!(a.kind, ExprKind::TypeArg(_))).collect();
                                for ((pname, pt), (a, at)) in decl.params.iter().zip(vals) {
                                    self.colors_at(a, Some(pt));
                                    if let Err(msg) = coerce_env(p, m, Some(pt), at, &env) {
                                        self.err(Diag::new(&C::TYPE_MISMATCH, format!("argument `{pname}` of `{}`: {msg}", path.join("::")), a.span));
                                    }
                                }
                                return match &decl.ret {
                                    Some(rt) => ann_env(p, m, rt, &env).unwrap_or(Ty::Dyn),
                                    None => Ty::Unit,
                                };
                            }
                            // `[]` given to a parameter declared a list of
                            // numbers (`merge(a, b, 0, 0, [])`) is that list:
                            // the shared empty one, not a list of unknown type
                            // converted at every call
                            if let FnKind::User(d) = &self.inf.p.fns[f].kind {
                                let m = self.inf.p.fns[f].module;
                                for (i, prm) in d.params.iter().enumerate() {
                                    if let (Some(t), Some(a)) = (&prm.ty, args.get(i))
                                        && is_empty_list(a)
                                        && matches!(argt[i], Ty::Arr(El::Dyn, _))
                                        && let Some(nt) = ann_in(self.inf.p, m, t).and_then(empty_branch_as)
                                    {
                                        self.out.exprs.insert(id(a), nt);
                                        argt[i] = nt;
                                    }
                                }
                            }
                            self.check_args_at_call(e, path, f, args, &mut argt);
                            // a lambda passed where the callee declares the
                            // function's parameter types (`more: fn(i64) -> bool`):
                            // typed with them, so its body works on numbers
                            // (it was typed with unknown ones, its arithmetic
                            // the runtime's generic operators: tokenize)
                            if let FnKind::User(d) = &self.inf.p.fns[f].kind {
                                let m = self.inf.p.fns[f].module;
                                for (i, prm) in d.params.iter().enumerate() {
                                    if let (Some(Type::Fn(want, ..)), Some(a)) = (&prm.ty, args.get(i))
                                        && let ExprKind::Lambda { params, .. } = &a.kind
                                        && params.len() == want.len()
                                    {
                                        let ts: Vec<Ty> = want
                                            .iter()
                                            .map(|t| match ann_in(self.inf.p, m, t) {
                                                Some(t @ (Ty::I64 | Ty::F64 | Ty::Bool)) => t,
                                                _ => Ty::Dyn,
                                            })
                                            .collect();
                                        if ts.iter().any(|t| *t != Ty::Dyn) {
                                            self.lambda(a, ts);
                                            // (the lambda itself is a function value)
                                            self.out.exprs.insert(id(a), Ty::Dyn);
                                        }
                                    }
                                }
                            }
                            // the prelude's `push(xs, x)`: a number onto a list of
                            // that kind of number gives such a list (the runtime
                            // keeps it typed), so a list grown in a loop stays typed
                            let pushed = self.push_of_numbers(f, &argt, args, id(e));
                            // the prelude's `flatten` of a list of lists: the one
                            // copy for lists of unknown type, as before lists of
                            // lists had a type. Rows of numbers go to the runtime's
                            // concat either way and the result is typed below, so a
                            // copy for `[[i64]]` only adds code: inlined into a
                            // parallel `¨` (the benchmark `diff`) it measured 6%
                            // slower on Windows on all cores, running the same
                            // instructions
                            let p = self.inf.p;
                            let fm = &p.mods[p.fns[f].module];
                            if p.fns[f].name == "flatten" && fm.name == "prelude" && fm.package == "std" {
                                for t in argt.iter_mut() {
                                    if matches!(t, Ty::Arr(El::Rows(_), _)) {
                                        *t = Ty::Arr(El::Dyn, 0);
                                    }
                                }
                            }
                            // `e else { … }`: the value inside an Option or Result
                            if fm.name == "prelude" && fm.package == "std" && matches!(p.fns[f].name.as_str(), "__has_value" | "__value_of") {
                                match argt.first().copied() {
                                    Some(Ty::Obj(t)) if matches!(p.types[obj_tid(t)].name.as_str(), "Option" | "Result") => {
                                        if p.fns[f].name == "__value_of" {
                                            let inner = obj_args(t).first().copied().unwrap_or(Ty::Dyn);
                                            self.call_user(id(e), f, argt);
                                            return if inner == Ty::Never { Ty::Dyn } else { inner };
                                        }
                                    }
                                    Some(t) if p.fns[f].name == "__has_value" && !matches!(t, Ty::Dyn | Ty::Never) => {
                                        let tn = match t {
                                            Ty::Obj(o) => p.types[obj_tid(o)].name.clone(),
                                            t => show(p, t),
                                        };
                                        self.err(
                                            Diag::new(&C::LET_ELSE_TYPE, format!("`else` after a value needs an Option or Result, found `{tn}`"), e.span)
                                                .note("`e else { … }` gives the value inside `Some` or `Ok`, else the block"),
                                        );
                                    }
                                    Some(Ty::Never) if p.fns[f].name == "__value_of" => return Ty::Never,
                                    _ => {}
                                }
                            }
                            let r = self.call_user(id(e), f, argt);
                            if let Some(t) = pushed {
                                return t;
                            }
                            // the prelude's `flatten(xs ¨ (x => …))` whose lambda gives a
                            // list of numbers, texts, records or lists: a list of those
                            // (the result is made typed once, here; everything after
                            // it then runs typed instead of on values of unknown type)
                            if let Some(el) = self.flatten_of_lists(f, args)
                                && matches!(r, Ty::Dyn | Ty::Arr(El::Dyn, _))
                            {
                                return Ty::Arr(el, 0);
                            }
                            r
                        }
                        Some(Resolved::Variant(t, v)) => {
                            let p = self.inf.p;
                            let td = &p.types[t];
                            let (fields, tm, vname) = (&td.variants()[v].fields, td.module, &td.variants()[v].name);
                            // `Some(42)`: bind the type parameters from the field values
                            let mut env = Vec::new();
                            let mut conflict = None;
                            for (ft, at) in fields.iter().zip(&argt) {
                                unify(p, tm, ft, *at, &td.decl.params, &mut env, &mut conflict);
                            }
                            if let Some(m) = conflict {
                                self.err(Diag::new(&C::TYPE_MISMATCH, format!("`{vname}`: {m}"), e.span));
                            }
                            for (i, (ft, at)) in fields.iter().zip(&argt).enumerate() {
                                self.colors_at(&args[i], Some(ft));
                                if let Err(m) = coerce_env(p, tm, Some(ft), *at, &env) {
                                    self.err(Diag::new(&C::TYPE_MISMATCH, format!("field {} of `{vname}`: {m}", i + 1), args[i].span));
                                }
                            }
                            let targs: Vec<Ty> =
                                td.decl.params.iter().map(|n| env.iter().find(|(m, _)| m == n).map(|(_, t)| *t).unwrap_or(Ty::Never)).collect();
                            obj(t, &targs)
                        }
                        _ => Ty::Dyn,
                    },
                    // any other callee produces a function value: `make_adder(1)(2)`
                    _ => {
                        self.expr(callee);
                        Ty::Dyn
                    }
                }
            }
            ExprKind::Index { base, index } => {
                let b = self.expr(base);
                let kt = self.expr(index);
                if let ExprKind::Tuple(ix) = &index.kind {
                    // m[i, j] of an array of rank 2 or more: one index per
                    // dimension an element, fewer the cell they pick
                    if let Ty::Shaped(id) = b {
                        let (el, d) = (shape_el(id), shape_dims(id));
                        if ix.len() > d.len() {
                            self.err(Diag::new(&C::TYPE_MISMATCH, format!("{} indices for an array of {} dimensions ({b})", ix.len(), d.len()), index.span));
                            return Ty::Dyn;
                        }
                        self.check_dims(ix, &d);
                        return shaped(el, &d[ix.len()..]);
                    }
                    return if b == Ty::Never { Ty::Never } else { Ty::Dyn }; // m[i, j]
                }
                // m[i] of an array of rank 2 or more: row i (a cell of one
                // dimension less)
                if let Ty::Shaped(id) = b
                    && (kt.is_int() || kt == Ty::Bool)
                {
                    let (el, d) = (shape_el(id), shape_dims(id));
                    self.check_dims(std::slice::from_ref(&**index), &d);
                    return shaped(el, &d[1..]);
                }
                // a number has no elements: `px[0]` where `m ¨ (px => …)`
                // hands each number of a matrix, not its rows, stopped the
                // program when it ran
                if matches!(b, Ty::I64 | Ty::F64 | Ty::Bool | Ty::I32 | Ty::F32 | Ty::Int(_)) {
                    let p = self.inf.p;
                    self.err(
                        Diag::new(&C::TYPE_MISMATCH, format!("cannot index a number: this is `{}`, not a list", show(p, b)), base.span)
                            .note("`xs ¨ f` hands `f` each element: each number of a list of numbers, and of a matrix too, not its rows")
                            .help("for a matrix's rows, index it by row (`⍳ (⍴ m)[0] ¨ (r => m[r, 0])`), or `⍉` it and work on each column whole"),
                    );
                    return Ty::Dyn;
                }
                if let Ty::Map(id) = b {
                    let (mk, _) = map_kv(id);
                    if !self.compatible_with(mk, kt) {
                        self.err(Diag::new(&C::TYPE_MISMATCH, format!("a key of this map: expected {}, found {}", show(self.inf.p, mk), show(self.inf.p, kt)), index.span));
                    }
                }
                // `xs[is]` with a list of indices: those elements (as `xs ⊇ is`)
                if is_index_list(kt)
                    && let Ty::Arr(el, _) = b
                    && el != El::Char
                {
                    return Ty::Arr(el, 0);
                }
                match b {
                    Ty::Arr(el, _) => Ty::of_el(el),
                    Ty::Map(id) => match map_kv(id).1 {
                        Ty::Never => Ty::Dyn,
                        v => v,
                    },
                    Ty::Never => Ty::Never,
                    _ => Ty::Dyn,
                }
            }
            ExprKind::Unary { op, expr } => {
                let t = self.expr(expr);
                if *op == UnOp::BitNot
                    && matches!(t, Ty::F64 | Ty::F32 | Ty::Char | Ty::Arr(El::F64 | El::F32 | El::Char | El::Str, _))
                {
                    self.err(Diag::new(&C::NO_OPERATOR, "`~` needs an integer (or a bool)", expr.span));
                    return Ty::Dyn;
                }
                let el = match t {
                    Ty::Arr(x, _) => Ty::of_el(x),
                    t => t,
                };
                if el.is_complex() && matches!(op, UnOp::Not | UnOp::BitNot) {
                    self.err(Diag::new(&C::NO_OPERATOR, format!("operator `{}` is not defined for complex numbers", if *op == UnOp::Not { "not" } else { "~" }), e.span));
                    return Ty::Dyn;
                }
                let scalar = |s: Ty| match (op, s) {
                    // the magnitude of a complex number: a real number
                    (UnOp::Abs, Ty::C64 | Ty::C128) => Ty::F64,
                    (UnOp::Neg, s @ (Ty::C64 | Ty::C128)) => s,
                    (UnOp::Not, _) => Ty::Bool,
                    (UnOp::BitNot, Ty::Bool) => Ty::Bool,
                    (UnOp::BitNot, Ty::Dyn) => Ty::Dyn,
                    (UnOp::BitNot, s @ (Ty::I32 | Ty::Int(_))) => s,
                    (UnOp::BitNot, _) => Ty::I64,
                    (_, Ty::F64) => Ty::F64,
                    (_, s @ (Ty::F32 | Ty::I32 | Ty::Int(_))) => s,
                    (_, Ty::Dyn) => Ty::Dyn,
                    _ => Ty::I64,
                };
                match t {
                    Ty::Never => Ty::Never,
                    Ty::Arr(el, n) => Ty::Arr(scalar(Ty::of_el(el)).el(), n),
                    s if s.is_scalar() => scalar(s),
                    _ => Ty::Dyn,
                }
            }
            ExprKind::Binary { op, lhs, rhs } => {
                let mut a = self.expr(lhs);
                let mut b = self.expr(rhs);
                let elem = |t: Ty| match t {
                    Ty::Arr(x, _) => Ty::of_el(x),
                    t => t,
                };
                // a number written in the program takes the 32-bit type of
                // the other side: `z * 0.5` on an f32 is f32, `n + 1` on an
                // i32 is i32 (as Go's constants)
                if let Some(t) = literal_as(lhs, elem(b)) {
                    a = t;
                    self.retype_literal(lhs, t);
                } else if let Some(t) = literal_as(rhs, elem(a)) {
                    b = t;
                    self.retype_literal(rhs, t);
                }
                // a byte of a text (`w[i]`, a char) compared with a text
                // written in the program: one byte, `w[i] == "("`, is a byte
                // test giving one truth value (the literal becomes that
                // byte); empty, longer, or a character of several bytes, it
                // can never be equal (E0412). (A text in a variable compares
                // with each of its bytes, as before: its length is not known)
                if matches!(op, BinOp::Eq | BinOp::Ne | BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge) {
                    let lit = |x: &Expr| match &x.kind {
                        ExprKind::Str(s) => Some(s.clone()),
                        _ => None,
                    };
                    let pair = match (a, b) {
                        (Ty::Char, _) => lit(rhs).map(|s| (rhs, s)),
                        (_, Ty::Char) => lit(lhs).map(|s| (lhs, s)),
                        _ => None,
                    };
                    if let Some((l, s)) = pair {
                        if s.len() == 1 {
                            self.retype_literal(l, Ty::Char);
                        } else {
                            let n = s.chars().count();
                            let (what, help) = match n {
                                0 => (
                                    "an empty text".to_string(),
                                    "a byte is never empty: to test for the end of the text, compare the index with `≢ w`".to_string(),
                                ),
                                1 => (
                                    format!("`{s}`, a character of {} bytes", s.len()),
                                    format!(
                                        "compare its bytes, `slice(w, i, i + {}) == \"{s}\"`, or the characters: `chars(w)[k] == \"{s}\"`",
                                        s.len()
                                    ),
                                ),
                                _ => (
                                    format!("a text of {n} characters"),
                                    format!("compare a slice of the text, `slice(w, i, i + {}) == \"{s}\"`, or one byte: `w[i] == \"(\"`", s.len()),
                                ),
                            };
                            self.err(
                                Diag::new(&C::CHAR_TEXT_COMPARE, format!("comparing a byte of a text with {what}"), e.span)
                                    .note("indexing a text, `w[i]`, gives one byte (a `char`): it compares only with a text of one ASCII character")
                                    .help(help),
                            );
                        }
                        return Ty::Bool;
                    }
                }
                let whole = |t: Ty| matches!(elem(t), Ty::Obj(_) | Ty::Tup(_));
                if matches!(op, BinOp::Eq | BinOp::Ne) && (whole(a) || whole(b)) {
                    // structural equality: same type, compared field by field
                    // (elementwise when either side is a list)
                    let (x, y) = (elem(a), elem(b));
                    let comparable = compatible(x, y);
                    if !comparable {
                        let p = self.inf.p;
                        self.err(
                            Diag::new(&C::TYPE_MISMATCH, format!("comparing a {} with a {} is always false", show(p, a), show(p, b)), e.span)
                                .help("`==` compares values of the same type, field by field"),
                        );
                    }
                    return if a == Ty::Never || b == Ty::Never {
                        Ty::Never
                    } else if matches!(a, Ty::Arr(_, _)) || matches!(b, Ty::Arr(_, _)) {
                        Ty::Arr(El::Bool, same_len(a, b))
                    } else {
                        Ty::Bool
                    };
                }
                if matches!(a, Ty::Obj(_)) || matches!(b, Ty::Obj(_)) {
                    self.err(Diag::new(&C::NO_OPERATOR, format!("operator `{}` is not defined for records and variants (use `match`)", op.symbol()), e.span));
                    return Ty::Dyn;
                }
                // complex numbers have no order (and no floored division,
                // remainder, `and`/`or` or bits)
                if elem(a).is_complex() || elem(b).is_complex() {
                    let bad = match op {
                        BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge => Some("complex numbers have no order: compare their magnitudes, `math::abs(z) < math::abs(w)`, or their parts, `math::re(z) < math::re(w)`"),
                        BinOp::Add | BinOp::Sub | BinOp::Mul | BinOp::Div | BinOp::Eq | BinOp::Ne => None,
                        _ => Some("complex numbers take `+ - × ÷`, `==` and `≠`"),
                    };
                    if let Some(help) = bad {
                        self.err(Diag::new(&C::NO_OPERATOR, format!("operator `{}` is not defined for complex numbers", op.symbol()), e.span).help(help));
                        return Ty::Dyn;
                    }
                }
                if op.is_bitwise() {
                    let el = |t: Ty| match t {
                        Ty::Arr(x, _) => Ty::of_el(x),
                        t => t,
                    };
                    for (t, side) in [(a, lhs), (b, rhs)] {
                        let t = el(t);
                        if matches!(t, Ty::F64 | Ty::Char | Ty::Arr(_, _)) || (t == Ty::Bool && op.is_shift()) {
                            let what = match t {
                                Ty::F64 => "a float",
                                Ty::Bool => "a bool",
                                _ => "text",
                            };
                            self.err(
                                Diag::new(&C::NO_OPERATOR, format!("`{}` needs integers, but this is {what}", op.symbol()), side.span)
                                    .help("bitwise operators work on integers (and `& | ^` also on bools)"),
                            );
                            return Ty::Dyn;
                        }
                    }
                }
                // a text times a whole number: each byte's code multiplied
                // (`"x" * 3` is `[360]`), never the text repeated, which is
                // what it reads as (Python's `"x" * 3`)
                if *op == BinOp::Mul {
                    let text = |t: Ty| matches!(t, Ty::Arr(El::Char, _));
                    let whole = |t: Ty| t.is_int();
                    if (text(a) && whole(b)) || (whole(a) && text(b)) {
                        self.err(
                            Diag::new(&C::TYPE_MISMATCH, "a text multiplied by a number: this multiplies the code of each of its bytes, it does not repeat the text", e.span)
                                .note("a text is a list of bytes: arithmetic on it works on their codes (`\"x\" * 3` is `[360]`)")
                                .help("to repeat a text, `repeat(s, n)` (`repeat(\"x\", 3)` is `\"xxx\"`); for the codes of its bytes, `bytes::of_text(s) * n`"),
                        );
                        return Ty::Dyn;
                    }
                }
                // two arrays element by element: their sizes must agree,
                // where both are known or named
                if let (Ty::Shaped(i), Ty::Shaped(j)) = (a, b)
                    && let (di, dj) = (shape_dims(i), shape_dims(j))
                    && di.len() == dj.len()
                    && let Some(k) = (0..di.len()).find(|&k| dims_clash(di[k], dj[k]))
                {
                    self.err(Diag::new(
                        &C::BAD_SIZED_LIST,
                        format!("the arrays' sizes do not fit: {a} {} {b} works element by element, but dimension {k} is {} on the left and {} on the right", op.symbol(), show_dim(di[k]), show_dim(dj[k])),
                        e.span,
                    ));
                    return Ty::Dyn;
                }
                binary_ty(*op, a, b)
            }
            ExprKind::Tuple(xs) => {
                let ts: Vec<Ty> = xs.iter().map(|x| self.expr(x)).collect();
                if ts.contains(&Ty::Never) {
                    return Ty::Never;
                }
                Ty::Tup(tuple_id(&ts))
            }
            ExprKind::Interp(parts) => {
                for part in parts {
                    if let InterpPart::Expr(x) = part {
                        self.expr(x);
                    }
                }
                Ty::Arr(El::Char, 0)
            }
            ExprKind::Named { value, .. } => {
                self.expr(value);
                Ty::Dyn
            }
            ExprKind::Record { path, fields } => {
                let p = self.inf.p;
                let Some(Resolved::Type(t)) = p.lookup(self.module, path) else { return Ty::Dyn };
                let td = &p.types[t];
                let TypeKind::Record(decl) = &td.decl.kind else { return Ty::Dyn };
                let vts: Vec<Ty> = fields.iter().map(|(_, v, _)| self.expr(v)).collect();
                // a field not known yet: the record is not either (an early
                // guess at its shape would stick, types only grow)
                if vts.contains(&Ty::Never) {
                    return Ty::Never;
                }
                let mut env = Vec::new();
                let mut conflict = None;
                for ((n, _, _), vt) in fields.iter().zip(&vts) {
                    if let Some((_, ft, _)) = decl.iter().find(|(d, _, _)| d == n) {
                        unify(p, td.module, ft, *vt, &td.decl.params, &mut env, &mut conflict);
                    }
                }
                if let Some(m) = conflict {
                    self.err(Diag::new(&C::TYPE_MISMATCH, format!("`{}`: {m}", td.name), e.span));
                }
                for ((n, v, sp), vt) in fields.iter().zip(&vts) {
                    if let Some((_, ft, _)) = decl.iter().find(|(d, _, _)| d == n) {
                        self.colors_at(v, Some(ft));
                        match coerce_env(p, td.module, Some(ft), *vt, &env) {
                            Err(m) => self.err(Diag::new(&C::TYPE_MISMATCH, format!("field `{n}` of `{}`: {m}", td.name), *sp)),
                            Ok(ft) => {
                                if let Some((m, at)) = const_out_of_range(v, ft) {
                                    self.err(Diag::new(&C::TYPE_MISMATCH, format!("field `{n}` of `{}`: {m}", td.name), at));
                                }
                            }
                        }
                    }
                }
                // a type argument taken from a value is the general type (no
                // list lengths): `{ b with xs: … }` may give a field of type
                // `T` a list of another length. The lengths of this value's
                // list fields are its shape (below), which `with` updates
                for (_, t) in env.iter_mut() {
                    *t = no_lens(*t);
                }
                let targs: Vec<Ty> =
                    td.decl.params.iter().map(|n| env.iter().find(|(m, _)| m == n).map(|(_, t)| *t).unwrap_or(Ty::Never)).collect();
                // the shape: list fields given lists of known length keep it
                let lens: Vec<u8> = decl
                    .iter()
                    .map(|(n, ft, _)| {
                        let vt = fields.iter().zip(&vts).find(|((m, _, _), _)| m == n).map(|(_, vt)| *vt);
                        shape_len(ann_env(p, td.module, ft, &env).unwrap_or(Ty::Dyn), vt)
                    })
                    .collect();
                obj_shaped(t, &targs, &lens)
            }
            ExprKind::Field { base, name } => {
                let b = self.expr(base);
                self.field_ty(b, name, e.span)
            }
            ExprKind::With { base, fields } => {
                let b = self.expr(base);
                for (n, v, sp) in fields {
                    let vt = self.expr(v);
                    if let Ty::Obj(t) = b {
                        let p = self.inf.p;
                        let tid = obj_tid(t);
                        let td = &p.types[tid];
                        match &td.decl.kind {
                            TypeKind::Record(decl) => match decl.iter().find(|(d, _, _)| d == n) {
                                Some((_, ft, _)) => {
                                    self.colors_at(v, Some(ft));
                                    if let Err(m) = coerce_to(p, field_type(p, tid, b, ft), vt) {
                                        self.err(Diag::new(&C::TYPE_MISMATCH, format!("field `{n}` of `{}`: {m}", td.name), *sp));
                                    }
                                }
                                None => self.err(Diag::new(&C::NO_FIELD, format!("`{}` has no field `{n}`", td.name), *sp)),
                            },
                            TypeKind::Union(_) => self.err(Diag::new(&C::UNION_NOT_RECORD, format!("`{}` is a union; `with` works on records", td.name), e.span)),
                        }
                    }
                }
                // the updated fields' new lengths
                if let Ty::Obj(oid) = b
                    && let TypeKind::Record(decl) = &self.inf.p.types[obj_tid(oid)].decl.kind
                {
                    let p = self.inf.p;
                    let tid = obj_tid(oid);
                    let mut lens = obj_lens(oid);
                    lens.resize(decl.len(), 0);
                    for (n, v, _) in fields {
                        if let Some(i) = decl.iter().position(|(d, _, _)| d == n) {
                            let vt = self.out.exprs.get(&id(v)).copied();
                            let declared = ann_env(p, p.types[tid].module, &decl[i].1, &inst_env(p, oid)).unwrap_or(Ty::Dyn);
                            lens[i] = shape_len(declared, vt);
                        }
                    }
                    return obj_shaped(tid, &obj_args(oid), &lens);
                }
                // `v.xy = w`: a swizzle written (the parser's `{ v with xy: w }`)
                if let Ty::Arr(el, n) = b
                    && numeric_el(el)
                    && fields.iter().all(|(f, _, _)| mimic_syntax::ast::swizzle(f).is_some())
                {
                    for (f, v, sp) in fields {
                        let ix = mimic_syntax::ast::swizzle(f).unwrap_or_default();
                        self.swizzle_in(f, &ix, n, *sp);
                        if (1..ix.len()).any(|k| ix[..k].contains(&ix[k])) {
                            self.err(Diag::new(&C::TYPE_MISMATCH, format!("`.{f}` is written to: each element may be named once"), *sp));
                        }
                        let vt = self.out.exprs.get(&id(v)).copied().unwrap_or(Ty::Dyn);
                        let fits = match vt {
                            Ty::Never | Ty::Dyn => true,
                            Ty::Arr(e, k) => ix.len() > 1 && numeric_el(e) && (k == 0 || k as usize == ix.len()),
                            t => ix.len() == 1 && (t.is_int() || matches!(t, Ty::F64 | Ty::F32 | Ty::Bool | Ty::C64 | Ty::C128)),
                        };
                        if !fits {
                            let want = if ix.len() == 1 { "a number".to_string() } else { format!("a list of {} numbers", ix.len()) };
                            self.err(Diag::new(&C::TYPE_MISMATCH, format!("`.{f}` takes {want}, found {}", show(self.inf.p, vt)), *sp));
                        }
                    }
                    return b;
                }
                match b {
                    Ty::Obj(_) | Ty::Never => b,
                    _ => {
                        self.err(Diag::new(&C::TYPE_NOT_KNOWN, "`with` needs a value whose record type is known here", base.span)
                            .note("annotate the parameter or binding, e.g. `u: User`"));
                        Ty::Dyn
                    }
                }
            }
            ExprKind::Match { scrut, arms } => {
                let st = self.expr(scrut);
                let mut out = Ty::Never;
                for arm in arms {
                    self.scopes.push(IdMap::default());
                    self.bind_pattern(&arm.pat, st);
                    if let Some(g) = &arm.guard {
                        self.expr(g);
                    }
                    out = out.join(self.expr(&arm.body));
                    self.scopes.pop();
                }
                out
            }
            ExprKind::Prim { prim, args } => {
                let a = self.expr(&args[0]);
                if *prim == Prim::Each {
                    let el = match a {
                        Ty::Arr(el, _) => Ty::of_el(el),
                        Ty::Shaped(id) => Ty::of_el(shape_el(id)),
                        Ty::Never => return Ty::Never,
                        s => s,
                    };
                    let r = match &args[1].kind {
                        ExprKind::Lambda { .. } => self.lambda(&args[1], vec![el]),
                        ExprKind::Path(path) if path.len() == 1 && self.lookup(&path[0]).is_some() => Ty::Dyn,
                        ExprKind::Path(path) => match self.inf.p.lookup(self.module, path) {
                            Some(Resolved::Fn(f)) => self.call_user(id(e), f, vec![el]),
                            _ => Ty::Dyn,
                        },
                        _ => {
                            self.expr(&args[1]);
                            Ty::Dyn
                        }
                    };
                    return match (a, r) {
                        (_, Ty::Never) => Ty::Never,
                        (Ty::Arr(_, n), r) => Ty::Arr(r.el(), fixed_len(r.el(), n as usize)),
                        // (¨ keeps the shape)
                        (Ty::Shaped(d), r) => shaped_or_dyn(r.el(), &shape_dims(d)),
                        (Ty::Dyn, _) => Ty::Dyn, // a list or a scalar: not known here
                        (_, r) => r,             // `¨` on a scalar applies f once
                    };
                }
                // xs ▷ trail(+) / gather(+) over numbers (+ × max min): the
                // running results are numbers of the same kind, and the
                // whole gathered is one (the runtime scans such lists typed)
                if matches!(prim, Prim::Trail | Prim::Gather)
                    && let Ty::Arr(el @ (El::I64 | El::F64), _) = a
                    && matches!(&args[1].kind, ExprKind::OpRef(BinOp::Add | BinOp::Mul | BinOp::Max | BinOp::Min))
                {
                    return if *prim == Prim::Trail { Ty::Arr(el, 0) } else { Ty::of_el(el) };
                }
                // xs ▷ trail((a, b) => …) / gather(…) over numbers, with a
                // lambda that gives back the same kind of number: typed as
                // (number, number) → number, so its body compiles typed
                // (code generation folds it in a loop, nothing boxed)
                if matches!(prim, Prim::Trail | Prim::Gather)
                    && let Ty::Arr(el @ (El::I64 | El::F64), _) = a
                    && matches!(&args[1].kind, ExprKind::Lambda { params, .. } if params.len() == 2)
                {
                    let t = Ty::of_el(el);
                    if self.lambda(&args[1], vec![t, t]) == t {
                        // (the lambda itself: a function value)
                        self.out.exprs.insert(id(&args[1]), Ty::Dyn);
                        return if *prim == Prim::Trail { Ty::Arr(el, 0) } else { t };
                    }
                }
                // x ▷ evolve(n, step) / x ▷ settle(step, done): the step
                // function takes the state; when it gives back the same type,
                // the state keeps that type throughout (else it is dynamic)
                if matches!(prim, Prim::Evolve | Prim::Settle) && a != Ty::Never && a != Ty::Dyn {
                    let (step, done) = if *prim == Prim::Evolve {
                        self.expr(&args[1]);
                        (&args[2], None)
                    } else {
                        (&args[1], Some(&args[2]))
                    };
                    let ExprKind::Lambda { params, .. } = &step.kind else {
                        args.iter().skip(1).for_each(|x| {
                            self.expr(x);
                        });
                        return Ty::Dyn;
                    };
                    if params.len() != 1 {
                        args.iter().skip(1).for_each(|x| {
                            self.expr(x);
                        });
                        return Ty::Dyn;
                    }
                    // a start that is `[]`, or a tuple with `[]` parts
                    // (`(0, [], marks)`): those lists take the type the step
                    // gives them, a list of i64 or of f64, when the step then
                    // gives back the state it was given (else the state was
                    // dynamic, and so was every function using it)
                    let a = self.empty_lists_from_step(&args[0], a, step);
                    let r = self.lambda(step, vec![a]);
                    // the same record, its list fields' known lengths aside
                    // (a start built from `[x]` knows one): the record type
                    // without them is the state throughout
                    let same_record = matches!((a, r), (Ty::Obj(x), Ty::Obj(y)) if x != y && obj_tid(x) == obj_tid(y) && obj_args(x) == obj_args(y));
                    // the same kind of list, its length changing (a message
                    // schedule grown by `push` from 16 words): a list of that
                    // kind of any length is the state throughout
                    let same_list = matches!((a, r), (Ty::Arr(x, n), Ty::Arr(y, m)) if x == y && n != m && !matches!(x, El::Dyn));
                    let (a, r) = if same_record {
                        let Ty::Obj(x) = a else { unreachable!() };
                        let plain = obj(obj_tid(x), &obj_args(x));
                        (plain, self.lambda(step, vec![plain]))
                    } else if same_list {
                        let Ty::Arr(x, _) = a else { unreachable!() };
                        let plain = Ty::Arr(x, 0);
                        (plain, self.lambda(step, vec![plain]))
                    } else {
                        (a, r)
                    };
                    let st = if r == a {
                        a
                    } else {
                        if r != Ty::Never {
                            self.lambda(step, vec![Ty::Dyn]);
                        }
                        Ty::Dyn
                    };
                    if let Some(d) = done {
                        match &d.kind {
                            ExprKind::Lambda { params, .. } if params.len() == 1 => {
                                self.lambda(d, vec![st]);
                                self.out.exprs.insert(id(d), Ty::Dyn);
                            }
                            _ => {
                                self.expr(d);
                            }
                        }
                    }
                    // the lambdas themselves are function values
                    self.out.exprs.insert(id(step), Ty::Dyn);
                    return if r == Ty::Never { Ty::Never } else { st };
                }
                let b = if args.len() > 1 { self.expr(&args[1]) } else { Ty::Unit };
                let extra: Vec<Ty> = args.iter().skip(2).map(|x| self.expr(x)).collect();
                // ∘. ∙ ⍤ ⌹: their checks and results (crate::products)
                if matches!(prim, Prim::Outer | Prim::Inner | Prim::Rank | Prim::Solve) {
                    let tys: Vec<Ty> = [a, b].into_iter().take(args.len()).chain(extra).collect();
                    if tys.contains(&Ty::Never) {
                        return Ty::Never;
                    }
                    if let Some((i, msg)) = crate::products::arg_error(self.inf.p, *prim, args, &tys) {
                        self.err(Diag::new(&C::TYPE_MISMATCH, msg, args[i].span));
                        return Ty::Dyn;
                    }
                    return crate::products::result_ty(*prim, args, &tys);
                }
                if a == Ty::Never || b == Ty::Never {
                    return Ty::Never;
                }
                if let Some((i, msg)) = glyph_arg_error(self.inf.p, *prim, a, b) {
                    self.err(Diag::new(&C::TYPE_MISMATCH, msg, args[i].span));
                    return Ty::Dyn;
                }
                // ⍳ 5: five numbers, a length the compiler knows
                if *prim == Prim::Iota && args.len() == 1
                    && let ExprKind::Int(k) = args[0].kind {
                        return Ty::Arr(El::I64, fixed_len(El::I64, k.max(0) as usize));
                    }
                // x ⥊ [n] of a number: one dimension, n copies of it, a list
                // of that number's type (`0 ⥊ [64]`, `prev ⥊ [k + 1]`; more
                // dimensions stay dynamic, the runtime knows their shape)
                if *prim == Prim::Reshape
                    && matches!(a, Ty::I64 | Ty::F64)
                    && matches!(&args[1].kind, ExprKind::Array(xs) if xs.len() == 1)
                {
                    return Ty::Arr(if a == Ty::F64 { El::F64 } else { El::I64 }, 0);
                }
                // xs ⥊ [r c] (two dimensions or more, written out, or a list
                // of known length such as `⍴ m`): an array of that rank, its
                // dimensions those written as numbers
                if *prim == Prim::Reshape
                    && let Some(el) = match a {
                        Ty::I64 | Ty::F64 | Ty::Bool => Some(a.el()),
                        Ty::Arr(el, _) if shaped_el(el) => Some(el),
                        Ty::Shaped(id) => Some(shape_el(id)),
                        _ => None,
                    }
                    && let Some(dims) = match (&args[1].kind, b) {
                        (ExprKind::Array(xs), _) if xs.len() >= 2 => Some(xs.iter().map(|x| match x.kind {
                            ExprKind::Int(n) if n >= 1 && n <= u32::MAX as i64 => n as u32,
                            _ => 0,
                        }).collect::<Vec<u32>>()),
                        (_, Ty::Arr(El::I64, n)) if n >= 2 => Some(vec![0; n as usize]),
                        _ => None,
                    }
                {
                    return shaped_ty(el, &dims);
                }
                // m ⊠ n: the matrices' sizes must fit, where both are known
                if *prim == Prim::MatMul
                    && let (Ty::Shaped(i), Ty::Shaped(j)) = (a, b)
                    && let (di, dj) = (shape_dims(i), shape_dims(j))
                    && di.len() == 2
                    && dj.len() == 2
                    && dims_clash(di[1], dj[0])
                {
                    self.err(Diag::new(&C::BAD_SIZED_LIST, format!("the matrices' sizes do not fit: {a} ⊠ {b} needs as many columns on the left ({}) as rows on the right ({})", show_dim(di[1]), show_dim(dj[0])), e.span));
                    return Ty::Dyn;
                }
                prim_ty(*prim, a, b)
            }
            // a lambda as a value: its parameters can be anything
            ExprKind::Lambda { params, .. } => {
                let n = params.len();
                self.lambda(e, vec![Ty::Dyn; n]);
                Ty::Dyn
            }
            ExprKind::If { cond, then, els } => {
                self.expr(cond);
                let mut t = self.block(then);
                match els {
                    Some(x) => {
                        let mut u = self.expr(x);
                        // `e else { … }` (written by the parser as this `if`):
                        // the block gives the type of the value inside, or
                        // leaves (`return`)
                        if is_or_else(cond) && u == Ty::Unit && t != Ty::Unit {
                            self.err(
                                Diag::new(&C::ELSE_MUST_RETURN, "the `else` block gives nothing: give a value of the type inside, or end with `return`", x.span)
                                    .note("it runs when the value is `None` or `Err`, so it stands in for the value inside"),
                            );
                        } else if is_or_else(cond) && !matches!(t, Ty::Dyn | Ty::Never) && !matches!(u, Ty::Dyn | Ty::Never) && t.join(u) != t {
                            self.err(
                                Diag::new(&C::TYPE_MISMATCH, format!("the `else` block gives `{}`, but the value inside is `{}`", show(self.inf.p, u), show(self.inf.p, t)), x.span)
                                    .note("give a value of the same type, or leave with `return`"),
                            );
                        }
                        // a branch that is a number written in the program
                        // takes the other's f32 or i32: `if c { 0 } else { n }`
                        if let Some(lit) = then.tail.as_deref().filter(|l| is_literal(l))
                            && let Some(nt) = literal_branch_as(lit, u)
                        {
                            self.retype_literal(lit, nt);
                            t = nt;
                        } else if let Some(lit) = tail_literal(x)
                            && let Some(nt) = literal_branch_as(lit, t)
                        {
                            self.retype_literal(lit, nt);
                            self.out.exprs.insert(id(x.as_ref()), nt);
                            u = nt;
                        }
                        // a branch that is `[]` takes the other's list of
                        // numbers: `if run > 0 { run_byte(run) } else { [] }`
                        // is a `[i64]`, not a list of unknown type (which
                        // sent every use of it the generic way)
                        if let Some(nt) = empty_branch_as(u)
                            && let Some(lit) = then.tail.as_deref().filter(|l| then.stmts.is_empty() && is_empty_list(l))
                        {
                            self.out.exprs.insert(id(lit), nt);
                            t = nt;
                        } else if let Some(nt) = empty_branch_as(t)
                            && let Some(lit) = tail_empty_list(x)
                        {
                            self.out.exprs.insert(id(lit), nt);
                            self.out.exprs.insert(id(x.as_ref()), nt);
                            u = nt;
                        }
                        t.join(u)
                    }
                    None => t.join(Ty::Unit),
                }
            }
            ExprKind::Block(b) | ExprKind::Unsafe(b) => self.block(b),
        }
    }
}

impl Walk<'_, '_> {
    /// A loop's start `init` (typed `a`) that is `[]`, or a tuple literal
    /// with `[]` parts: retyped with those lists of i64, or else of f64, or
    /// else lists of rows of either, when the step (one parameter) gives
    /// back that state (list lengths aside); else `a` as it was.
    fn empty_lists_from_step(&mut self, init: &Expr, a: Ty, step: &Expr) -> Ty {
        let empties: Vec<&Expr> = match (&init.kind, a) {
            (_, Ty::Arr(El::Dyn, _)) if is_empty_list(init) => vec![init],
            (ExprKind::Tuple(xs), Ty::Tup(t)) => {
                let ts = tuple_elems(t);
                xs.iter().zip(&ts).filter(|(x, t)| is_empty_list(x) && matches!(t, Ty::Arr(El::Dyn, _))).map(|(x, _)| x).collect()
            }
            _ => vec![],
        };
        if empties.is_empty() {
            return a;
        }
        let with = |el: El| match a {
            Ty::Tup(t) => {
                let ts = tuple_elems(t);
                let ExprKind::Tuple(xs) = &init.kind else { unreachable!() };
                let parts: Vec<Ty> = xs.iter().zip(&ts).map(|(x, t)| if is_empty_list(x) && matches!(t, Ty::Arr(El::Dyn, _)) { Ty::Arr(el, 0) } else { *t }).collect();
                Ty::Tup(tuple_id(&parts))
            }
            _ => Ty::Arr(el, 0),
        };
        // (or rows of them, pushed one at a time: a list of lists)
        let rows = |t: Ty| El::Rows(rows_id(t));
        for el in [El::I64, El::F64, rows(Ty::Arr(El::I64, 0)), rows(Ty::Arr(El::F64, 0))] {
            let try_a = with(el);
            let r = self.lambda(step, vec![try_a]);
            // the step's lists may differ in their known lengths: the state
            // is the join, if the step gives that back too
            let j = try_a.join(r);
            let typed = |t: &Ty| !matches!(t, Ty::Dyn | Ty::Never | Ty::Arr(El::Dyn, _));
            let all_typed = match j {
                Ty::Tup(t) => tuple_elems(t).iter().all(typed),
                t => typed(&t),
            };
            if r == Ty::Never || !all_typed || self.lambda(step, vec![j]) != j {
                continue;
            }
            // (each `[]` itself, by its node: `x` is a reference to one)
            for x in &empties {
                self.out.exprs.insert(id(*x), Ty::Arr(el, 0));
            }
            self.out.exprs.insert(id(init), j);
            return j;
        }
        a
    }

    /// The type of `base.name`.
    fn field_ty(&mut self, base: Ty, name: &str, span: mimic_syntax::Span) -> Ty {
        let p = self.inf.p;
        match base {
            Ty::Never => Ty::Never,
            Ty::Tup(id) => {
                let e = tuple_elems(id);
                match name.parse::<usize>() {
                    Ok(i) if i < e.len() => e[i],
                    _ => {
                        self.err(Diag::new(&C::NO_FIELD, format!("this tuple has {} elements; `.{name}` is not one of them", e.len()), span));
                        Ty::Dyn
                    }
                }
            }
            Ty::Dyn => Ty::Dyn, // looked up by name at run time
            Ty::Obj(t) => {
                let tid = obj_tid(t);
                let td = &p.types[tid];
                match &td.decl.kind {
                    TypeKind::Record(decl) => match decl.iter().find(|(d, _, _)| d == name) {
                        Some((_, ft, _)) => field_type(p, tid, base, ft),
                        None => {
                            self.err(Diag::new(&C::NO_FIELD, format!("`{}` has no field `{name}`", td.name), span));
                            Ty::Dyn
                        }
                    },
                    TypeKind::Union(_) => {
                        self.err(Diag::new(&C::UNION_NOT_RECORD, format!("`{}` is a union: use `match` to get at its fields", td.name), span));
                        Ty::Dyn
                    }
                }
            }
            // a swizzle: `v.x`, `v.zyx`, `c.rgb` of a list of numbers
            Ty::Arr(el, n) if numeric_el(el) && mimic_syntax::ast::swizzle(name).is_some() => {
                let ix = mimic_syntax::ast::swizzle(name).unwrap_or_default();
                self.swizzle_in(name, &ix, n, span);
                if ix.len() == 1 { Ty::of_el(el) } else { Ty::Arr(el, fixed_len(el, ix.len())) }
            }
            other => {
                let mut d = Diag::new(&C::NO_FIELD, format!("`.{name}`: a {} has no fields", show(p, other)), span);
                if matches!(other, Ty::Arr(el, _) if numeric_el(el)) {
                    d = d.help("a swizzle picks elements of a list of numbers by `x y z w` or `r g b a`, one to four of one set (`v.zyx`, `c.rgb`)");
                }
                self.err(d);
                Ty::Dyn
            }
        }
    }

    /// A swizzle's letters past a list's known length (E0217).
    fn swizzle_in(&mut self, name: &str, ix: &[usize], n: u32, span: mimic_syntax::Span) {
        if n > 0
            && let Some(&i) = ix.iter().find(|&&i| i >= n as usize)
        {
            let letter = name.chars().nth(ix.iter().position(|&j| j == i).unwrap_or(0)).unwrap_or('?');
            self.err(Diag::new(&C::BAD_SIZED_LIST, format!("`.{name}`: `{letter}` is element {i}, and this list has {n}"), span));
        }
    }

    /// Bind the variables of a pattern matched against a value of type `t`.
    fn bind_pattern(&mut self, pat: &Pattern, t: Ty) {
        match pat {
            Pattern::Wild(_) => {}
            Pattern::Bind(n, _) => {
                self.out.binds.insert(id(pat), t);
                self.scopes.last_mut().unwrap().insert(n.clone(), (id(pat), t));
            }
            Pattern::Lit(e) => {
                let lt = self.expr(e);
                // a byte of a text matched against a text: as `w[i] == "("`
                if t == Ty::Char
                    && let ExprKind::Str(s) = &e.kind
                {
                    if s.len() == 1 {
                        self.retype_literal(e, Ty::Char);
                    } else {
                        self.err(
                            Diag::new(&C::CHAR_TEXT_COMPARE, format!("this pattern is a text of {} bytes, but the value is one byte of a text", s.len()), e.span)
                                .note("indexing a text, `w[i]`, gives one byte (a `char`): it matches only a text of one ASCII character")
                                .help("match one-character literals (`\"(\" => …`), or match a slice of the text: `match slice(w, i, i + 2) { … }`"),
                        );
                    }
                    return;
                }
                if t.is_scalar() && lt.is_scalar() && (t == Ty::Bool) != (lt == Ty::Bool) {
                    self.err(Diag::new(&C::TYPE_MISMATCH, format!("this pattern is a {lt}, but the value is a {t}"), e.span));
                }
            }
            Pattern::Tuple(ps, _) => {
                let elems = match t {
                    Ty::Tup(id) => tuple_elems(id),
                    _ => vec![Ty::Dyn; ps.len()],
                };
                for (i, a) in ps.iter().enumerate() {
                    self.bind_pattern(a, elems.get(i).copied().unwrap_or(Ty::Dyn));
                }
            }
            Pattern::Route(parts, span) => {
                if !matches!(t, Ty::Arr(El::Char, _) | Ty::Dyn | Ty::Never) {
                    self.err(Diag::new(&C::TYPE_MISMATCH, format!("a route pattern matches a str, but the value is {}", show(self.inf.p, t)), *span));
                }
                let mut k = 0;
                for part in parts {
                    if let RoutePart::Capture { name, ty } = part {
                        let ct = match ty.as_deref() {
                            Some("i64") => Ty::I64,
                            Some("f64") => Ty::F64,
                            _ => Ty::Arr(El::Char, 0),
                        };
                        self.out.route_binds.insert((id(pat), k), ct);
                        self.scopes.last_mut().unwrap().insert(name.clone(), (id(pat) + 1 + k, ct));
                        k += 1;
                    }
                }
            }
            Pattern::Variant { path, args, .. } => {
                let p = self.inf.p;
                let Some(Resolved::Variant(tid, v)) = p.lookup(self.module, path) else { return };
                let td = &p.types[tid];
                if let Ty::Obj(st) = t
                    && obj_tid(st) != tid
                {
                    self.err(Diag::new(&C::TYPE_MISMATCH, format!("this pattern is a `{}`, but the value is a `{}`", td.name, show(p, t)), pat.span()));
                }
                let fts: Vec<Ty> = td.variants()[v].fields.iter().map(|f| field_type(p, tid, t, f)).collect();
                for (a, ft) in args.iter().zip(fts) {
                    self.bind_pattern(a, ft);
                }
            }
            Pattern::Or(alts, _) => {
                for a in alts {
                    self.bind_pattern(a, t);
                }
            }
            Pattern::Range { lo, hi, span } => {
                let (a, b) = (self.expr(lo), self.expr(hi));
                for x in [a, b] {
                    if !matches!(x, Ty::I64 | Ty::F64) {
                        self.err(Diag::new(&C::TYPE_MISMATCH, format!("a range pattern needs numbers, found {}", show(self.inf.p, x)), *span));
                    }
                }
                if !matches!(t, Ty::I64 | Ty::F64 | Ty::Dyn | Ty::Never) {
                    self.err(Diag::new(&C::TYPE_MISMATCH, format!("a range pattern matches a number, but the value is {}", show(self.inf.p, t)), *span));
                }
            }
            Pattern::As(inner, n, _) => {
                self.bind_pattern(inner, t);
                self.out.binds.insert(id(pat), t);
                self.scopes.last_mut().unwrap().insert(n.clone(), (id(pat), t));
            }
            Pattern::Record { path, fields, .. } => {
                let p = self.inf.p;
                let Some(Resolved::Type(tid)) = p.lookup(self.module, path) else { return };
                let td = &p.types[tid];
                if let Ty::Obj(st) = t
                    && obj_tid(st) != tid
                {
                    self.err(Diag::new(&C::TYPE_MISMATCH, format!("this pattern is a `{}`, but the value is a `{}`", td.name, show(p, t)), pat.span()));
                }
                let TypeKind::Record(fs) = &td.decl.kind else { return };
                for (f, a) in fields {
                    let ft = fs.iter().find(|(n, _, _)| n == f).map(|(_, ft, _)| field_type(p, tid, t, ft)).unwrap_or(Ty::Dyn);
                    self.bind_pattern(a, ft);
                }
            }
            Pattern::Array { elems, rest, span } => {
                let el = match t {
                    Ty::Arr(e, _) => Ty::of_el(e),
                    Ty::Dyn | Ty::Never => Ty::Dyn,
                    other => {
                        self.err(Diag::new(&C::TYPE_MISMATCH, format!("an array pattern matches an array or string, but the value is {}", show(self.inf.p, other)), *span));
                        Ty::Dyn
                    }
                };
                for a in elems {
                    self.bind_pattern(a, el);
                }
                if let Some(Some(n)) = rest {
                    // the rest has the array's own type; keyed one past the pattern
                    let rt = if let Ty::Arr(e, _) = t { Ty::Arr(e, 0) } else { Ty::Dyn };
                    self.out.binds.insert(id(pat) + 1, rt);
                    self.scopes.last_mut().unwrap().insert(n.clone(), (id(pat) + 1, rt));
                }
            }
        }
    }
}

/// A number written in the program that the sized whole-number type it is
/// given to cannot hold (`let x: u8 = 300`, `[1 70000]` given to a `[u16]`):
/// the message and the number's place, for an error when checking. (A u64
/// takes any number written in hexadecimal, binary or octal as its bit
/// pattern: `0xFFFF_FFFF_FFFF_FFFF`.)
pub fn const_out_of_range(e: &Expr, to: Ty) -> Option<(String, Span)> {
    let k = match to {
        Ty::Arr(el, _) => el.int_k()?,
        t => t.int_k()?,
    };
    let check = |x: &Expr| -> Option<(String, Span)> {
        let (v, neg) = match &x.kind {
            ExprKind::Int(v) => (*v, false),
            ExprKind::Unary { op: UnOp::Neg, expr } => match expr.kind {
                ExprKind::Int(v) => (v.wrapping_neg(), true),
                _ => return None,
            },
            _ => return None,
        };
        let ok = if k == Ik::U64 { !neg || v == 0 } else { k.fits(v) };
        if ok {
            return None;
        }
        let (lo, hi) = k.range();
        let hi = if k == Ik::U64 { u64::MAX.to_string() } else { hi.to_string() };
        Some((format!("`{v}` does not fit in a {}, which holds {lo} … {hi}", k.name()), x.span))
    };
    match (&e.kind, to) {
        (ExprKind::Array(xs), Ty::Arr(..)) => xs.iter().find_map(check),
        (_, Ty::Arr(..)) => None,
        _ => check(e),
    }
}

/// Result type of a binary operator.
pub fn binary_ty(op: BinOp, a: Ty, b: Ty) -> Ty {
    use BinOp::*;
    if a == Ty::Never || b == Ty::Never {
        return Ty::Never;
    }
    // strings compare as whole values
    if matches!(op, Eq | Ne | Lt | Le | Gt | Ge) && a == Ty::Arr(El::Char, 0) && b == Ty::Arr(El::Char, 0) {
        return Ty::Bool;
    }
    // "a" + "b" joins strings
    if op == Add && a == Ty::Arr(El::Char, 0) && b == Ty::Arr(El::Char, 0) {
        return Ty::Arr(El::Char, 0);
    }
    // (xl, yl: the operand is a list; see num_join)
    let scalar = |x: Ty, xl: bool, y: Ty, yl: bool| -> Ty {
        match op {
            Eq | Ne | Lt | Le | Gt | Ge | And | Or => Ty::Bool,
            BitAnd | BitOr | BitXor if x == Ty::Bool && y == Ty::Bool => Ty::Bool,
            BitAnd | BitOr | BitXor | Shl | Shr | UShr if x == Ty::Dyn || y == Ty::Dyn => Ty::Dyn,
            BitAnd | BitOr | BitXor | Shl | Shr | UShr if num_join(x, xl, y, yl).int_k().is_some() => num_join(x, xl, y, yl),
            BitAnd | BitOr | BitXor | Shl | Shr | UShr => Ty::I64,
            _ if x == Ty::Dyn || y == Ty::Dyn => Ty::Dyn,
            Div => match num_join(x, xl, y, yl) {
                t if t.is_float() || t.is_complex() => t,
                _ => Ty::F64, // integers divided: a float
            },
            _ => num_join(x, xl, y, yl),
        }
    };
    match (a, b) {
        (x, y) if x.is_scalar() && y.is_scalar() => scalar(x, false, y, false),
        // a list of rows of numbers and a number, or two such lists (other
        // than `==`/`!=`, which compare whole rows): row by row, a list of
        // rows of what each row gives (as the runtime and a matrix do)
        (Ty::Arr(El::Rows(r), _), y) if y.is_scalar() && num_rows(rows_of(r)) => rows_ty(binary_ty(op, rows_of(r), y)),
        (x, Ty::Arr(El::Rows(r), _)) if x.is_scalar() && num_rows(rows_of(r)) => rows_ty(binary_ty(op, x, rows_of(r))),
        (Ty::Arr(El::Rows(r), _), Ty::Arr(El::Rows(q), _)) if !matches!(op, Eq | Ne) && num_rows(rows_of(r)) && num_rows(rows_of(q)) => rows_ty(binary_ty(op, rows_of(r), rows_of(q))),
        (Ty::Arr(x, n), y) if y.is_scalar() => Ty::Arr(scalar(Ty::of_el(x), true, y, false).el(), n),
        (x, Ty::Arr(y, n)) if x.is_scalar() => Ty::Arr(scalar(x, false, Ty::of_el(y), true).el(), n),
        (Ty::Arr(x, n), Ty::Arr(y, m)) => Ty::Arr(scalar(Ty::of_el(x), true, Ty::of_el(y), true).el(), if n == m { n } else { 0 }),
        // an array of rank 2 or more and a number, or two of the same rank:
        // element by element, the same dimensions
        (Ty::Shaped(i), y) if y.is_unboxed() => shaped_or_dyn(scalar(Ty::of_el(shape_el(i)), true, y, false).el(), &shape_dims(i)),
        (x, Ty::Shaped(i)) if x.is_unboxed() => shaped_or_dyn(scalar(x, false, Ty::of_el(shape_el(i)), true).el(), &shape_dims(i)),
        (Ty::Shaped(i), Ty::Shaped(j)) if shape_dims(i).len() == shape_dims(j).len() => {
            shaped_or_dyn(scalar(Ty::of_el(shape_el(i)), true, Ty::of_el(shape_el(j)), true).el(), &join_dims(&shape_dims(i), &shape_dims(j)))
        }
        (Ty::Arr(_, _), _) | (_, Ty::Arr(_, _)) => Ty::Dyn,
        _ => Ty::Dyn,
    }
}

/// The type a number written in the program takes next to a value of
/// type `other`: f32 for a float (or an integer) next to an f32, i32 for an
/// integer that fits next to an i32; None to keep its own.
fn literal_as(e: &Expr, other: Ty) -> Option<Ty> {
    let (lit, neg) = match &e.kind {
        ExprKind::Unary { op: UnOp::Neg, expr } => (expr.as_ref(), true),
        _ => (e, false),
    };
    match (&lit.kind, other) {
        (ExprKind::Float(_), Ty::F32) => Some(Ty::F32),
        (ExprKind::Int(v), t) if t.int_k().is_some() => {
            let v = if neg { v.checked_neg()? } else { *v };
            t.int_k()?.fits(v).then_some(t)
        }
        _ => None,
    }
}

fn is_literal(e: &Expr) -> bool {
    match &e.kind {
        ExprKind::Int(_) | ExprKind::Float(_) => true,
        ExprKind::Unary { op: UnOp::Neg, expr } => matches!(expr.kind, ExprKind::Int(_) | ExprKind::Float(_)),
        _ => false,
    }
}

/// The literal an `else` branch is (`else { 0 }`), if it is one.
fn tail_literal(e: &Expr) -> Option<&Expr> {
    match &e.kind {
        ExprKind::Block(b) if b.stmts.is_empty() => b.tail.as_deref().filter(|l| is_literal(l)),
        _ => is_literal(e).then_some(e),
    }
}

/// The test of an `if` the parser wrote for `e else { … }`.
fn is_or_else(cond: &Expr) -> bool {
    matches!(&cond.kind, ExprKind::Call { callee, .. } if matches!(&callee.kind, ExprKind::Path(p) if p.len() == 1 && p[0] == "__has_value"))
}

fn is_empty_list(e: &Expr) -> bool {
    matches!(&e.kind, ExprKind::Array(xs) if xs.is_empty())
}

/// The `[]` an `else` branch is (`else { [] }`), if it is one.
fn tail_empty_list(e: &Expr) -> Option<&Expr> {
    match &e.kind {
        ExprKind::Block(b) if b.stmts.is_empty() => b.tail.as_deref().filter(|l| is_empty_list(l)),
        _ => is_empty_list(e).then_some(e),
    }
}

/// The type a `[]` branch takes next to a branch of type `other`: a list of
/// numbers or bytes, of any length.
fn empty_branch_as(other: Ty) -> Option<Ty> {
    match other {
        Ty::Arr(el @ (El::I64 | El::F64 | El::U8), _) => Some(Ty::Arr(el, 0)),
        _ => None,
    }
}

/// The type a literal branch takes next to a branch of type `other`.
fn literal_branch_as(e: &Expr, other: Ty) -> Option<Ty> {
    let (lit, neg) = match &e.kind {
        ExprKind::Unary { op: UnOp::Neg, expr } => (expr.as_ref(), true),
        _ => (e, false),
    };
    match (&lit.kind, other) {
        (ExprKind::Float(_) | ExprKind::Int(_), Ty::F32) => Some(Ty::F32),
        (ExprKind::Int(v), t) if t.int_k().is_some() => {
            let v = if neg { v.checked_neg()? } else { *v };
            t.int_k()?.fits(v).then_some(t)
        }
        _ => None,
    }
}

/// The number type of arithmetic on `x` and `y` (`xl`, `yl`: a list's
/// elements). Floats beat integers; between two widths of the same kind, a
/// list keeps its own type against a single value (`[f32] * 0.5` stays
/// `[f32]`), else the wider wins. The runtime (arith_dtype) does the same.
pub fn num_join(x: Ty, xl: bool, y: Ty, yl: bool) -> Ty {
    // `u4`, `i12`: computed as the type they are stored as
    let odd = |t: Ty| match t {
        Ty::Int(k) if !k.exact() => k.storage_ty(),
        t => t,
    };
    let (x, y) = (odd(x), odd(y));
    if x == Ty::Dyn || y == Ty::Dyn {
        return Ty::Dyn;
    }
    // complex beats every real number; c64 next to c128 as f32 next to f64,
    // and c64 next to an f64 is c128 unless one side is a list
    let (cx, cy) = (x.is_complex(), y.is_complex());
    if cx || cy {
        let wide = |t: Ty| matches!(t, Ty::C128 | Ty::F64);
        return match (x, y) {
            (Ty::C64, Ty::C64) => Ty::C64,
            (Ty::C64, t) | (t, Ty::C64) if !wide(t) => Ty::C64,
            (Ty::C64, _) if xl != yl => if xl { Ty::C64 } else { Ty::C128 },
            (_, Ty::C64) if xl != yl => if yl { Ty::C64 } else { Ty::C128 },
            _ => Ty::C128,
        };
    }
    let (fx, fy) = (x.is_float(), y.is_float());
    if fx != fy {
        return if fx { x } else { y };
    }
    if fx {
        return if x == y {
            x
        } else if xl != yl {
            if xl { x } else { y }
        } else {
            Ty::F64
        };
    }
    // whole numbers: i64 unless a sized type is involved. A truth value, a
    // character or a single u8 next to one joins it (a u8 next to an i8:
    // i16, which holds both, unless the i8s are a list); between two, a
    // list keeps its type against a single value, else [`join_ints`]; next
    // to an i64 or a list of bytes (read as i64s), a list keeps its type
    // against a single value, else i64 (u64: u64, as in C). (As the
    // runtime's `arith_dtype`; a u8 next to a u8 stays one.)
    let small = |t: Ty, l: bool| matches!(t, Ty::Bool | Ty::Char) || (t == Ty::Int(Ik::U8) && !l);
    if x == y {
        return if x.int_k().is_some() { x } else { Ty::I64 };
    }
    let sized = |t: Ty| t.int_k().is_some_and(|k| k != Ik::U8);
    match (sized(x), sized(y)) {
        (false, false) => Ty::I64,
        (true, true) => {
            if xl != yl {
                if xl { x } else { y }
            } else {
                join_ints(x.int_k().unwrap(), y.int_k().unwrap())
            }
        }
        (zx, _) => {
            let (z, zl, o, ol) = if zx { (x, xl, y, yl) } else { (y, yl, x, xl) };
            if small(o, ol) {
                if o == Ty::Int(Ik::U8) && z == Ty::Int(Ik::I8) && !zl { Ty::Int(Ik::I16) } else { z }
            } else if zl != ol {
                if zl { z } else { Ty::I64 }
            } else if z == Ty::Int(Ik::U64) {
                z
            } else {
                Ty::I64
            }
        }
    }
}

/// An array of `el` with these dimensions, when it holds numbers or truth
/// values; else of no fixed type.
fn shaped_or_dyn(el: El, dims: &[u32]) -> Ty {
    if shaped_el(el) { shaped(el, dims) } else { Ty::Dyn }
}

/// The element of a reduction (`+/`, `×/`, `⌈/`, `⌊/`) of numbers of `el`.
fn reduce_el(el: El) -> El {
    if el == El::F64 { El::F64 } else { El::I64 }
}

/// The element of `⊠` of numbers of `x` and `y`.
fn matmul_el(x: El, y: El) -> El {
    if x == El::F64 || y == El::F64 { El::F64 } else { El::I64 }
}

/// The result of a primitive with an array of rank 2 or more among its
/// arguments, when the checker knows it (None: as of any other value).
pub fn shaped_prim(p: Prim, a: Ty, b: Ty) -> Option<Ty> {
    // (a vector times a matrix, or a matrix times a vector: of no fixed
    // type, as before matrices had types, since a value declared `[f64]`
    // may hold a matrix until 0.4.7)
    let Ty::Shaped(id) = a else { return None };
    let (el, d) = (shape_el(id), shape_dims(id));
    Some(match p {
        Prim::Shape => Ty::Arr(El::I64, fixed_len(El::I64, d.len())),
        Prim::Len => Ty::I64,
        // the rows (the first dimension) reversed: the same dimensions
        Prim::Reverse => a,
        // along the last dimension: one dimension less
        Prim::Sum | Prim::Product | Prim::Maximum | Prim::Minimum => shaped(reduce_el(el), &d[..d.len() - 1]),
        // some of the rows (`m ↑ 1`), still of that rank
        Prim::Take | Prim::Drop if b.is_unboxed() => {
            let mut e = d.clone();
            e[0] = 0;
            shaped_ty(el, &e)
        }
        Prim::Transpose => {
            let mut e = d.clone();
            e.reverse();
            shaped_ty(el, &e)
        }
        Prim::Sqrt => shaped_ty(El::F64, &d),
        Prim::MatMul if d.len() == 2 => match b {
            Ty::Shaped(j) if shape_dims(j).len() == 2 => shaped(matmul_el(el, shape_el(j)), &[d[0], shape_dims(j)[1]]),
            _ => return None,
        },
        _ => return None,
    })
}

/// Whether `t` is a list of numbers or truth values, or of rows of them
/// (all the way down): what the runtime works on row by row.
pub fn num_rows(t: Ty) -> bool {
    match t {
        Ty::Arr(El::I64 | El::F64 | El::Bool | El::I32 | El::F32 | El::U8 | El::Int(_), _) => true,
        Ty::Arr(El::Rows(r), _) => num_rows(rows_of(r)),
        _ => false,
    }
}

/// A list whose rows are of type `row` (a list), or `Dyn` when the row
/// is not a list.
fn rows_ty(row: Ty) -> Ty {
    match row {
        Ty::Arr(..) => Ty::Arr(El::Rows(rows_id(no_lens(row))), 0),
        _ => Ty::Dyn,
    }
}

/// The type `+/ ×/ ⌈/ ⌊/` give of `a`: a list's elements folded; of a
/// list of rows of numbers, each row folded (as a matrix's are).
pub fn fold_ty(a: Ty) -> Ty {
    match a {
        Ty::Arr(El::Rows(r), _) if num_rows(rows_of(r)) => match fold_ty(rows_of(r)) {
            t if t.is_scalar() => Ty::Arr(t.el(), 0),
            t @ Ty::Arr(..) => Ty::Arr(El::Rows(rows_id(no_lens(t))), 0),
            _ => Ty::Dyn,
        },
        Ty::Arr(El::F64, _) => Ty::F64,
        Ty::Arr(El::F32, _) => Ty::F32,
        Ty::Arr(El::I32, _) => Ty::I32,
        Ty::Arr(El::Int(k), _) => Ty::Int(k),
        Ty::Arr(El::C64, _) => Ty::C64,
        Ty::Arr(El::C128, _) => Ty::C128,
        Ty::Arr(El::I64 | El::Bool | El::Char | El::U8, _) => Ty::I64,
        Ty::Arr(El::Dyn, _) | Ty::Dyn => Ty::Dyn,
        s => s, // reducing a scalar returns it
    }
}

/// Result type of a primitive (other than `¨`).
pub fn prim_ty(p: Prim, a: Ty, b: Ty) -> Ty {
    if let Some(t) = shaped_prim(p, a, b) {
        return t;
    }
    let reduce = fold_ty;
    match p {
        Prim::Iota | Prim::Shape | Prim::Range => Ty::Arr(El::I64, 0),
        Prim::Reverse => a,
        Prim::Sum | Prim::Product | Prim::Maximum | Prim::Minimum => reduce(a),
        Prim::Len => Ty::I64,
        Prim::Print => Ty::Unit,
        Prim::Take | Prim::Drop | Prim::Keep => match a {
            Ty::Arr(e, _) => Ty::Arr(e, 0), // the length changes
            _ => Ty::Dyn,
        },
        Prim::Gather | Prim::Trail | Prim::Evolve | Prim::Settle => Ty::Dyn,
        // rank ≥ 2 arrays are dynamic values for now (the runtime knows their shape)
        // (⍉ of a list of rows: a list of rows of the same kind)
        Prim::Transpose if matches!(a, Ty::Arr(El::Rows(_), _)) => match a {
            Ty::Arr(El::Rows(r), _) => Ty::Arr(El::Rows(rows_id(no_lens(rows_of(r)))), 0),
            _ => Ty::Dyn,
        },
        Prim::Reshape | Prim::Transpose | Prim::MatMul => Ty::Dyn,
        Prim::Each | Prim::Max | Prim::Min | Prim::Abs => {
            let _ = b;
            Ty::Dyn
        }
        // the array core (0.4.5)
        Prim::GradeUp | Prim::GradeDown | Prim::Where => Ty::Arr(El::I64, 0),
        Prim::In => match a {
            Ty::Arr(El::Char, _) => Ty::Bool, // a string: one value
            Ty::Arr(..) => Ty::Arr(El::Bool, 0),
            Ty::Dyn => Ty::Dyn,
            _ => Ty::Bool,
        },
        Prim::IndexOf => match b {
            Ty::Arr(El::Char, _) => Ty::I64,
            Ty::Arr(..) => Ty::Arr(El::I64, 0),
            Ty::Dyn => Ty::Dyn,
            _ => Ty::I64,
        },
        Prim::Select => match (a, b) {
            (Ty::Arr(El::Char, _), _) => Ty::Dyn,
            (Ty::Arr(el, _), Ty::Arr(..)) => Ty::Arr(el, 0),
            (Ty::Arr(el, _), i) if i.is_int() => Ty::of_el(el),
            _ => Ty::Dyn,
        },
        // the same elements, moved: the same list type (and length)
        Prim::ShiftRight | Prim::ShiftLeft | Prim::Rotate => match a {
            Ty::Arr(..) => a,
            _ => Ty::Dyn,
        },
        Prim::Encode => match b {
            i if i.is_int() => Ty::Arr(El::I64, 0),
            _ => Ty::Dyn,
        },
        Prim::Decode => match b {
            Ty::Arr(..) => Ty::I64,
            _ => Ty::Dyn,
        },
        Prim::Sqrt => match a {
            Ty::Arr(..) => Ty::Arr(El::F64, 0),
            Ty::Dyn => Ty::Dyn,
            _ => Ty::F64,
        },
        // ⌸ is the standard library's `group`: a map
        Prim::Group => Ty::Dyn,
        // not yet implemented (E0203 before types are inferred)
        // a mask as long as the right argument
        Prim::Find => Ty::Arr(El::Bool, 0),
        // lists of lists, typed when the rewrite is (mimic_check::glyph_runs)
        Prim::Windows | Prim::Stencil => Ty::Dyn,
        // (∘. ∙ ⍤ ⌹: crate::products, from all their arguments)
        Prim::Rank | Prim::Outer | Prim::Inner | Prim::Solve => Ty::Dyn,
        // whole values: one truth value
        Prim::DeepEqual => Ty::Bool,
        // numbers (0.4.6): of two numbers their product; of two vectors a
        // vector; of matrices (lists of rows) the same kind of rows
        Prim::Kron => match (a, b) {
            (x, y) if x.is_scalar() && y.is_scalar() => binary_ty(BinOp::Mul, x, y),
            (Ty::Arr(x, _), Ty::Arr(y, _)) if !matches!(x, El::Rows(_) | El::Dyn | El::Char | El::Str) && !matches!(y, El::Rows(_) | El::Dyn | El::Char | El::Str) => {
                Ty::Arr(binary_ty(BinOp::Mul, Ty::of_el(x), Ty::of_el(y)).el(), 0)
            }
            (Ty::Arr(El::Rows(r), _), Ty::Arr(El::Rows(q), _)) => match (rows_of(r), rows_of(q)) {
                (Ty::Arr(x, _), Ty::Arr(y, _)) if !matches!(x, El::Rows(_) | El::Dyn | El::Char | El::Str) && !matches!(y, El::Rows(_) | El::Dyn | El::Char | El::Str) => {
                    Ty::Arr(El::Rows(rows_id(Ty::Arr(binary_ty(BinOp::Mul, Ty::of_el(x), Ty::of_el(y)).el(), 0))), 0)
                }
                _ => Ty::Dyn,
            },
            _ => Ty::Dyn,
        },
        // the rows of a list of rows become its columns: the same type
        Prim::Adjoint => match a {
            Ty::Arr(El::Rows(r), _) => Ty::Arr(El::Rows(rows_id(no_lens(rows_of(r)))), 0),
            Ty::Arr(..) => Ty::Dyn,
            _ => Ty::Dyn,
        },
    }
}

/// Can `a ≡ b` ever be true: the same kind of value all the way down?
/// Numbers of any width and kind compare by value (as `==` does), a list's
/// length is not part of its type here, and what is not known until the
/// program runs fits anything.
pub fn deep_comparable(a: Ty, b: Ty) -> bool {
    let num = |t: Ty| matches!(t, Ty::I64 | Ty::F64 | Ty::I32 | Ty::F32 | Ty::C64 | Ty::C128 | Ty::Int(_));
    match (a, b) {
        _ if a == b => true,
        (Ty::Dyn | Ty::Never, _) | (_, Ty::Dyn | Ty::Never) => true,
        _ if num(a) && num(b) => true,
        // arrays of rank 2 or more: numbers of any kind, the runtime
        // compares their shapes
        (Ty::Shaped(..), Ty::Shaped(..)) => true,
        (Ty::Arr(x, _), Ty::Arr(y, _)) => {
            // text against text, never against numbers
            if (x == El::Char) != (y == El::Char) {
                return x == El::Dyn || y == El::Dyn;
            }
            x == El::Dyn || y == El::Dyn || deep_comparable(Ty::of_el(x), Ty::of_el(y))
        }
        (Ty::Obj(x), Ty::Obj(y)) => {
            obj_tid(x) == obj_tid(y) && {
                let (p, q) = (obj_args(x), obj_args(y));
                p.is_empty() || q.is_empty() || p.iter().zip(&q).all(|(s, t)| deep_comparable(*s, *t))
            }
        }
        (Ty::Tup(x), Ty::Tup(y)) => {
            let (p, q) = (tuple_elems(x), tuple_elems(y));
            p.len() == q.len() && p.iter().zip(&q).all(|(s, t)| deep_comparable(*s, *t))
        }
        (Ty::Map(x), Ty::Map(y)) => {
            let ((k1, v1), (k2, v2)) = (map_kv(x), map_kv(y));
            deep_comparable(k1, k2) && deep_comparable(v1, v2)
        }
        _ => false,
    }
}

/// Is `t` a list of whole numbers (indices: `xs[is]`, `xs ⊇ is`)?
pub fn is_index_list(t: Ty) -> bool {
    matches!(t, Ty::Arr(El::I64 | El::I32 | El::U8 | El::Int(_), _))
}

/// What a glyph of the array core says about arguments it cannot take
/// (`⍸ 3`, `√ "a"`), before it runs: `None` when they fit (or are not
/// known until the program runs).
pub fn glyph_arg_error(p: &Program, prim: Prim, a: Ty, b: Ty) -> Option<(usize, String)> {
    let info = prim.info();
    let name = format!("`{}` ({})", info.glyph, info.word);
    let num = |t: Ty| matches!(t, Ty::I64 | Ty::F64 | Ty::I32 | Ty::F32 | Ty::Int(_));
    let int = |t: Ty| t.is_int();
    let list = |t: Ty| matches!(t, Ty::Arr(..)) && t != Ty::Arr(El::Char, 0);
    // (an array of rank 2 or more: as before it had a type, the runtime's to check)
    let known = |t: Ty| !matches!(t, Ty::Dyn | Ty::Never | Ty::Arr(El::Dyn, _) | Ty::Shaped(..));
    let ints = |t: Ty| matches!(t, Ty::Arr(El::I64 | El::I32 | El::U8 | El::Bool | El::Int(_), _));
    // `xs ⌺ (k, f, fill)`: the fill is put where a read falls past an
    // edge, so it is of the elements' type (of a list of rows, the rows')
    if prim == Prim::Stencil
        && known(a)
        && list(a)
        && let Ty::Tup(id) = b
    {
        let parts = tuple_elems(id);
        if !matches!(parts.len(), 2 | 3) {
            return Some((1, format!("{name} takes a size and a function, and a fill if one is wanted: `img ⌺ (3, f)` or `img ⌺ (3, f, 0)`, not {}", show(p, b))));
        }
        let el = match a {
            Ty::Arr(El::Rows(r), _) => match rows_of(r) {
                Ty::Arr(e, _) => Ty::of_el(e),
                _ => Ty::Dyn,
            },
            Ty::Arr(e, _) => Ty::of_el(e),
            _ => Ty::Dyn,
        };
        if let [_, _, fill] = parts[..]
            && known(fill)
            && known(el)
            && fill != el
        {
            return Some((1, format!("{name}'s fill stands for a read past an edge, so it is of the elements' type, {}, not {}", show(p, el), show(p, fill))));
        }
    }
    match prim {
        Prim::GradeUp | Prim::GradeDown if known(a) && !list(a) => Some((0, format!("{name} takes a list, not {}", show(p, a)))),
        Prim::Where if known(a) && !ints(a) => Some((0, format!("{name} takes a list of truth values (or counts), not {}", show(p, a)))),
        Prim::In if known(b) && !matches!(b, Ty::Arr(..)) => Some((1, format!("{name} looks in a list, not {}", show(p, b)))),
        Prim::IndexOf if known(a) && !list(a) => Some((0, format!("{name} looks in a list, not {}", show(p, a)))),
        Prim::Select if known(a) && !list(a) => Some((0, format!("{name} takes its elements from a list, not {}", show(p, a)))),
        Prim::Select if known(b) && !int(b) && !is_index_list(b) => Some((1, format!("{name} takes an index or a list of indices, not {}", show(p, b)))),
        Prim::ShiftRight | Prim::ShiftLeft | Prim::Rotate if known(a) && !list(a) => Some((0, format!("{name} moves the elements of a list, not of {}", show(p, a)))),
        Prim::ShiftRight | Prim::ShiftLeft if known(b) && !int(b) && !matches!(b, Ty::Tup(_)) => Some((1, format!("{name} takes a whole number of places (or `(n, fill)`), not {}", show(p, b)))),
        Prim::Rotate if known(b) && !int(b) => Some((1, format!("{name} takes a whole number of places, not {}", show(p, b)))),
        Prim::Encode if known(a) && !ints(a) => Some((0, format!("{name} takes a list of whole-number radices on its left (`[24 60 60] ⊤ n`), not {}", show(p, a)))),
        Prim::Encode if known(b) && !int(b) && !ints(b) => Some((1, format!("{name} encodes a whole number (or each of a list of them), not {}", show(p, b)))),
        Prim::Decode if known(a) && !int(a) && !ints(a) => Some((0, format!("{name} takes a whole-number base or a list of radices on its left, not {}", show(p, a)))),
        Prim::Decode if known(b) && !ints(b) => Some((1, format!("{name} takes a list of whole-number digits on its right, not {}", show(p, b)))),
        Prim::Find if known(a) && !matches!(a, Ty::Arr(..)) => Some((0, format!("{name} looks for a list or a text (`[1 2] ⍷ xs`), not {}", show(p, a)))),
        Prim::Find if known(b) && !matches!(b, Ty::Arr(..)) => Some((1, format!("{name} looks in a list or a text, not {}", show(p, b)))),
        Prim::Windows if known(a) && !matches!(a, Ty::Arr(..)) => Some((0, format!("{name} takes the windows of a list or a text, not of {}", show(p, a)))),
        Prim::Windows if known(b) && !int(b) => Some((1, format!("{name} takes a whole-number window length (`xs ↕ 3`), not {}", show(p, b)))),
        Prim::Stencil if known(a) && !list(a) => Some((0, format!("{name} takes a list or a list of rows, not {}", show(p, a)))),
        Prim::Stencil if known(b) && !matches!(b, Ty::Tup(_)) => Some((1, format!("{name} takes a size and a function: `img ⌺ (3, f)` (or `img ⌺ (3, f, fill)`), not {}", show(p, b)))),
        Prim::Sqrt if known(a) && !num(a) && !matches!(a, Ty::Arr(El::I64 | El::F64 | El::I32 | El::F32 | El::U8 | El::Int(_), _)) => Some((0, format!("{name} takes a number or a list of numbers, not {}", show(p, a)))),
        Prim::DeepEqual if !deep_comparable(a, b) => Some((1, format!("{name} compares two values of the same kind, but this compares {} with {}: it could never be true", show(p, a), show(p, b)))),
        _ => None,
    }
}

/// Run inference and convert errors for `mimic check`.
pub fn check_types(p: &Program, library: bool) -> Vec<FileDiag> {
    infer(p, &default_roots(p, library)).errors
}

/// Where `fid` (specialised as `spec`) falls back to dynamic types: each
/// `let` whose value has no type known when compiling, each parameter
/// without a declared type that has none, and a result with none, with the
/// reason in words (from what makes the value). Such values are boxed and
/// checked when the program runs, through the runtime's generic paths. (An
/// expression of unknown type whose value lands somewhere typed, `out: []`
/// in a record, is not one.)
pub fn dynamic_origins(p: &Program, fid: FnId, spec: &Spec) -> Vec<(Span, String)> {
    use mimic_syntax::ast::{ExprKind as K, Stmt};
    let FnKind::User(d) = &p.fns[fid].kind else { return Vec::new() };
    let unknown = |t: Option<&Ty>| matches!(t, Some(Ty::Dyn | Ty::Arr(El::Dyn, _)));
    let mut out = Vec::new();
    for (k, prm) in d.params.iter().enumerate() {
        if unknown(spec.params.get(k)) && prm.ty.is_none() {
            out.push((prm.span, format!("parameter `{}` has no type and none is worked out from its calls (they give it values of different kinds): `{}: T` gives it one", prm.name, prm.name)));
        }
    }
    let module = p.fns[fid].module;
    let why = |e: &Expr| -> String {
        match &e.kind {
            K::Array(xs) if xs.is_empty() => "an empty list `[]` with nothing to give its elements a type: `⍬[i64]` (or `let x: [T] = …`) makes it typed".to_string(),
            K::Array(_) => "a list of values of different kinds".to_string(),
            K::Map(_) => "a map whose keys or values are of different kinds: `let m: [str: i64] = …` declares them".to_string(),
            K::If { .. } => "the branches of its `if` give values of different kinds".to_string(),
            K::Match { .. } => "the arms of its `match` give values of different kinds".to_string(),
            K::Call { callee, .. } => match &callee.kind {
                K::Path(path) => match p.lookup(module, path) {
                    Some(crate::Resolved::Fn(g)) if p.fns[g].is_extern() => format!("`{}` returns a value of any type: `let x: T = …` says which", path.join("::")),
                    Some(crate::Resolved::Fn(_)) => format!("`{}` returns a value of no fixed type (see why there)", path.join("::")),
                    _ => "a function value whose result has no fixed type".to_string(),
                },
                _ => "a function value whose result has no fixed type".to_string(),
            },
            K::Index { .. } => "an element of a list or map whose elements have no fixed type".to_string(),
            K::Field { .. } => "a field of a value of no fixed type".to_string(),
            _ => "its value's type is not known when compiling".to_string(),
        }
    };
    // every block of the body (expressions' blocks, `if`s' branches)
    let mut blocks: Vec<*const mimic_syntax::ast::Block> = vec![&d.body];
    d.body.walk(&mut |e| match &e.kind {
        K::Block(b) | K::Unsafe(b) => blocks.push(b),
        K::If { then, .. } => blocks.push(then),
        _ => {}
    });
    let mut seen = std::collections::HashSet::new();
    for b in blocks {
        // SAFETY: the blocks are parts of `d`'s body, borrowed for this call
        let b = unsafe { &*b };
        for st in &b.stmts {
            // (a matrix is a value of its own on purpose: the runtime knows
            // its shape, and its operations are whole-array ones)
            let matrix = |e: &Expr| matches!(&e.kind, K::Prim { prim: Prim::Reshape | Prim::Transpose | Prim::MatMul, .. });
            if let Stmt::Let { name, ty: None, value, span, .. } = st
                && unknown(spec.lets.get(&id(st)))
                && !matrix(value)
                && seen.insert(span.start)
            {
                // (the whole `let x = …`, as `mimic why` shows it)
                let whole = Span { end: value.span.end.max(span.end), ..*span };
                out.push((whole, format!("`{name}`: {}", why(value))));
            }
        }
    }
    if unknown(Some(&spec.ret)) && d.ret.is_none() && p.entry() != Some(fid) && !d.body.tail.as_deref().is_some_and(|t| matches!(&t.kind, K::Prim { prim: Prim::Reshape | Prim::Transpose | Prim::MatMul, .. })) {
        let tail = d.body.tail.as_deref();
        out.push((d.span, format!("its result has no fixed type: {}", tail.map(why).unwrap_or_else(|| "its value's type is not known when compiling".into()))));
    }
    out
}

/// The result of one of `linalg`'s runtime kernels, from its arguments'
/// types: a list of rows of numbers in gives rows of `f64` out (the runtime
/// makes a result of the kind it was given), a vector right-hand side a
/// vector of `f64`. `None`: the declared type (`any`).
fn linalg_ty(name: &str, args: &[Ty]) -> Option<Ty> {
    let rows = |t: &Ty| matches!(t, Ty::Arr(El::Rows(r), _) if matches!(rows_of(*r), Ty::Arr(El::I64 | El::F64 | El::I32 | El::F32 | El::U8 | El::Bool, _)));
    let vector = |t: &Ty| matches!(t, Ty::Arr(El::I64 | El::F64 | El::I32 | El::F32 | El::U8 | El::Bool, _));
    let f64_rows = Ty::Arr(El::Rows(rows_id(Ty::Arr(El::F64, 0))), 0);
    let matrix = |t: &Ty| matches!(t, Ty::Shaped(d) if shape_dims(*d).len() == 2);
    let f64_matrix = |t: &Ty| match t {
        Ty::Shaped(d) => shaped_ty(El::F64, &shape_dims(*d)),
        _ => Ty::Dyn,
    };
    match (name, args) {
        (_, a) if a.contains(&Ty::Never) => Some(Ty::Never),
        // (a matrix made by `⥊` in: one of f64 out, of the same size)
        ("inv" | "cholesky" | "__inv_as", [a, ..]) if matrix(a) => Some(f64_matrix(a)),
        ("solve" | "__solve_as", [a, b, ..]) if matrix(a) && matrix(b) => Some(f64_matrix(b)),
        ("__part", [_, _, like]) if matrix(like) => Some(shaped(El::F64, &[0, 0])),
        ("inv" | "cholesky" | "__inv_as", [a, ..]) if rows(a) => Some(f64_rows),
        ("solve" | "__solve_as", [_, b, ..]) if vector(b) => Some(Ty::Arr(El::F64, 0)),
        ("solve" | "__solve_as", [a, b, ..]) if rows(a) && rows(b) => Some(f64_rows),
        // one of lu's or qr's matrices, of the kind of `like`
        ("__part", [_, _, like]) if rows(like) => Some(f64_rows),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::SourceFile;
    use mimic_syntax::parser::parse_file;

    fn prog(src: &str) -> Program {
        let f = SourceFile { path: "m.mim".into(), display: "m.mim".into(), src: src.into(), ast: parse_file(src).unwrap(), package: "t".into() };
        let (p, d) = Program::build(vec![f], "t");
        assert!(d.is_empty());
        p
    }
    fn fid(p: &Program, n: &str) -> FnId {
        p.fns.iter().position(|f| f.name == n).unwrap()
    }

    /// Two inferences on threads at once in one process (tests, a server)
    /// intern into the same tables: each gives the types it gives alone
    /// (the ids may differ; the types they stand for do not).
    #[test]
    fn two_inferences_at_once() {
        let src = |tag: &str| {
            let mut s = String::from("module main\nfn main() {\n");
            for i in 0..40 {
                s.push_str(&format!("  print(f{i}(1))\n"));
            }
            s.push_str("}\nfn f0(a) { (a, a + 1) }\n");
            for i in 1..40 {
                let j = i - 1;
                s.push_str(&format!("fn f{i}(a) {{\n  print(f{j}(a))\n  let u = ({tag}{i}, (a, [a, a]), f0(a))\n  u\n}}\n"));
            }
            s
        };
        let shown = |p: &Program, t: &TypeInfo| {
            let mut v: Vec<String> = t
                .specs
                .iter()
                .map(|(k, s)| {
                    let mut es: Vec<String> = s.exprs.values().map(|t| show(p, *t)).collect();
                    es.sort();
                    format!("{} {:?} -> {} [{}]", p.fns[k.0].name, k.1.iter().map(|a| show(p, *a)).collect::<Vec<_>>(), show(p, s.ret), es.join(", "))
                })
                .collect();
            v.sort();
            v
        };
        let run = |p: &Program| mimic_syntax::par::with_threads(4, || infer_on(p, &default_roots(p, false), true));
        let (a, b) = (prog(&src("1.5 * ")), prog(&src("a - ")));
        let alone = (shown(&a, &run(&a)), shown(&b, &run(&b)));
        for _ in 0..4 {
            let both = std::thread::scope(|sc| {
                let x = sc.spawn(|| shown(&a, &run(&a)));
                let y = sc.spawn(|| shown(&b, &run(&b)));
                (x.join().unwrap(), y.join().unwrap())
            });
            assert_eq!(both, alone);
        }
    }

    #[test]
    fn recursion_and_scalars() {
        let p = prog("module main\nfn main() { print(fib(30)) }\nfn fib(n) {\n  if n < 2 {\n    return n\n  }\n  fib(n - 1) + fib(n - 2)\n}\n");
        let t = infer(&p, &default_roots(&p, false));
        assert!(t.errors.is_empty());
        assert_eq!(t.spec(&(fid(&p, "fib"), vec![Ty::I64])).ret, Ty::I64);
        assert_eq!(t.spec(&(fid(&p, "main"), vec![])).ret, Ty::Unit);
    }

    #[test]
    fn arrays_and_reductions() {
        let p = prog("module main\nfn main() { print(f(⍳ 20)) }\nfn f(xs) { (xs × 2.0 ▷ +/) + (xs ▷ ≢) }\n");
        let t = infer(&p, &default_roots(&p, false));
        // ⍳ 20: longer than MAX_FIXED, so its length is not carried
        assert_eq!(t.spec(&(fid(&p, "f"), vec![Ty::Arr(El::I64, 0)])).ret, Ty::F64);
        let p = prog("module main\nfn main() { print(f(⍳ 5)) }\nfn f(xs) { xs × 2 ▷ +/ }\n");
        let t = infer(&p, &default_roots(&p, false));
        // ⍳ 5: five numbers, a length the compiler knows
        assert_eq!(t.spec(&(fid(&p, "f"), vec![Ty::Arr(El::I64, 5)])).ret, Ty::I64);
    }

    /// `(0, [], xs) ▷ settle(step, done)`: the `[]` of the start takes the
    /// list type the step gives it, recorded for that node (it was recorded
    /// for a reference to it on the stack, a new key at every walk, so
    /// inference never settled and ran all its passes).
    #[test]
    fn empty_list_in_a_loop_start_is_typed() {
        let p = prog("module main\nfn main() { print(f(3)) }\nfn add(xs: [i64], x: i64) -> [i64] { xs }\nfn f(n: i64) -> [i64] {\n  let (_, open) = (0, []) ▷ settle(s => (s.0 + 1, add(s.1, s.0)), s => s.0 == n)\n  open\n}\n");
        let t = infer(&p, &default_roots(&p, false));
        assert!(t.errors.is_empty());
        let spec = t.spec(&(fid(&p, "f"), vec![Ty::I64]));
        let FnKind::User(d) = &p.fns[fid(&p, "f")].kind else { unreachable!() };
        let mut empty = None;
        d.body.walk(&mut |e: &Expr| {
            if is_empty_list(e) {
                empty = Some(id(e));
            }
        });
        assert_eq!(spec.exprs.get(&empty.unwrap()), Some(&Ty::Arr(El::I64, 0)));
        // every key is a node of the body (or a lambda's parameter)
        let mut nodes = HashSet::new();
        d.body.walk(&mut |e: &Expr| {
            nodes.insert(id(e));
        });
        assert!(spec.exprs.keys().all(|k| nodes.contains(k)), "an expression type recorded for no node of the body");
    }

    #[test]
    fn mixed_branches_are_dynamic() {
        let p = prog("module main\nfn main() { print(g(true)) }\nfn g(c) { if c { 1 } else { 2.5 } }\n");
        let t = infer(&p, &default_roots(&p, false));
        assert_eq!(t.spec(&(fid(&p, "g"), vec![Ty::Bool])).ret, Ty::Dyn);
    }

    #[test]
    fn annotations_coerce_and_report() {
        let p = prog("module main\nfn main() {\n  print(h(3))\n  print(k(2.5))\n}\nfn h(x: f64) -> f64 { x }\nfn k(n: i64) -> i64 { n }\n");
        let t = infer(&p, &default_roots(&p, false));
        assert_eq!(t.spec(&(fid(&p, "h"), vec![Ty::I64])).params, vec![Ty::F64], "i64 coerces into an f64 parameter");
        assert!(t.errors.iter().any(|e| e.diag.msg.contains("argument `n` of `k`: expected i64, found f64") && e.diag.span.line == 4), "{:?}", t.errors.iter().map(|e| &e.diag.msg).collect::<Vec<_>>());
    }

    #[test]
    fn mutation_joins() {
        let p = prog("module main\nfn main() {\n  let mut x = 1\n  x = 2.5\n  print(x)\n}\n");
        let t = infer(&p, &default_roots(&p, false));
        let s = t.spec(&(fid(&p, "main"), vec![]));
        assert!(s.lets.values().any(|t| *t == Ty::Dyn));
    }
}

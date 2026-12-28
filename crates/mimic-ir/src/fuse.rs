//! Fusion: a list made by a map (`let ys = xs × 2`) that only one later
//! map or reduction in the same region reads, once, is never built: its
//! computation moves into that reader's, so the two are one loop
//! (`ys ▷ +/` sums `xs × 2` element by element).
//!
//! Only within a region (a loop's step reads its own values each time;
//! moving a computation into a branch or a loop would change how often it
//! runs). A map read more than once moves into each reader when it is
//! small (at most [`SMALL`] operations: computing it again is cheaper than
//! building it) and every read is by a map or reduction of the region;
//! otherwise it is built once. (The old path's lazy lets, the same rule.)

/// The most operations a map read several times may have and still be
/// computed again where each reads it.
const SMALL: usize = 8;

use crate::{Function, Op, Piece, Region, Tree, Ty, Val};
use mimic_check::types::{El, Ty as C};
use mimic_syntax::ast::BinOp;

/// Fuses what can be fused in the whole function.
pub fn function(f: &mut Function) {
    let mut uses = vec![0u32; f.values as usize];
    count(&f.body, &mut uses);
    region(&mut f.body, &uses);
    // (counted again: a map moved into others reads its lists there)
    let mut uses = vec![0u32; f.values as usize];
    count(&f.body, &mut uses);
    joins(&mut f.body, &uses);
}

/// [`into_joins`] in every region.
fn joins(r: &mut Region, uses: &[u32]) {
    into_joins(r, uses);
    for inst in &mut r.insts {
        for g in regions_mut(&mut inst.op) {
            joins(g, uses);
        }
    }
}

fn regions_mut(op: &mut Op) -> Vec<&mut Region> {
    match op {
        Op::If { then, els, .. } => vec![then, els],
        Op::Loop { done, step, .. } => done.iter_mut().chain(std::iter::once(step)).collect(),
        _ => vec![],
    }
}

fn region(r: &mut Region, uses: &[u32]) {
    // until nothing moves: a chain `a`, `b = a × 2`, `c = b + 1` folds
    // into its last reader one step at a time
    while fuse_one(r, uses) {}
    for inst in &mut r.insts {
        match &mut inst.op {
            Op::If { then, els, .. } => {
                region(then, uses);
                region(els, uses);
            }
            Op::Loop { done, step, .. } => {
                if let Some(d) = done {
                    region(d, uses);
                }
                region(step, uses);
            }
            _ => {}
        }
    }
}

/// Moves one map into its only reader; whether one moved.
fn fuse_one(r: &mut Region, uses: &[u32]) -> bool {
    for j in 0..r.insts.len() {
        let mut leaves = Vec::new();
        match &r.insts[j].op {
            Op::Map(t) | Op::Reduce(_, t, _) => leaf_vals(t, &mut leaves),
            _ => continue,
        }
        for v in leaves {
            let n = uses.get(v.0 as usize).copied().unwrap_or(0);
            if n == 0 || r.result == Some(v) {
                continue;
            }
            // (a map writing bytes checks each one: never moved into a
            // reader, which would see the numbers unchecked)
            let Some(i) = r.insts[..j].iter().position(|x| x.dst == v && matches!(x.op, Op::Map(_)) && !matches!(x.ty, Ty::List(mimic_check::types::Ty::Arr(mimic_check::types::El::U8, 0)))) else { continue };
            let Op::Map(t) = &r.insts[i].op else { unreachable!() };
            // read once; or small, with every read a leaf of a map or a
            // reduction after it in this region
            if n > 1 {
                let leaf_reads: u32 = r.insts[i + 1..]
                    .iter()
                    .map(|x| match &x.op {
                        Op::Map(t) | Op::Reduce(_, t, _) => {
                            let mut ls = Vec::new();
                            leaf_vals(t, &mut ls);
                            ls.iter().filter(|w| **w == v).count() as u32
                        }
                        _ => 0,
                    })
                    .sum();
                if size(t) > SMALL || leaf_reads != n {
                    continue;
                }
            }
            let Op::Map(t) = r.insts.remove(i).op else { unreachable!() };
            for x in &mut r.insts[i..] {
                if let Op::Map(into) | Op::Reduce(_, into, _) = &mut x.op {
                    replace_leaf(into, v, &t);
                }
            }
            return true;
        }
    }
    false
}

/// A map whose list only a join after it in the region reads, as one of
/// its pieces (`⟪…, xs: bytes, …⟫`, `concat(concat(a, xs ¨ f), b)`): moved
/// into the join ([`Piece::Map`]), its elements written straight into their
/// place in the joined list; no list of its own is made, copied in and
/// freed. Its length is the length of the lists it reads.
///
/// The maps then run when the join is made, in the order they were made,
/// not where each was: their lengths first (the list is made at its whole
/// length), then their elements, then the join's own numbers (checked to
/// be bytes, as before). So only when nothing in between could tell:
/// - every other operation in between has no effect, at most it stops the
///   program (a check, a bit segment's range checked);
/// - a map with an effect (it calls a function, which may print) is moved
///   only alone, with nothing in between that may stop the program.
///
/// What can still differ is only which of two stops comes first when the
/// program would stop either way (as a map split over the cores names the
/// stop one core meets first).
fn into_joins(r: &mut Region, uses: &[u32]) {
    let mut j = 0;
    while j < r.insts.len() {
        let Op::Join(ps) = &r.insts[j].op else {
            j += 1;
            continue;
        };
        let jt = r.insts[j].ty;
        // (of i64 or of bytes, the join's kind the map's)
        if !matches!(jt, Ty::List(C::Arr(El::I64 | El::U8, 0))) {
            j += 1;
            continue;
        }
        // the maps it may take: (piece, the map's instruction), in the
        // order they were made
        let mut took: Vec<(usize, usize)> = Vec::new();
        for (k, p) in ps.iter().enumerate() {
            let Piece::Whole(v) = p else { continue };
            if uses.get(v.0 as usize) != Some(&1) || r.result == Some(*v) {
                continue;
            }
            let Some(i) = r.insts[..j].iter().position(|x| x.dst == *v) else { continue };
            if !matches!(r.insts[i].op, Op::Map(_)) || r.insts[i].ty != jt || took.last().is_some_and(|&(_, m)| m > i) {
                continue;
            }
            took.push((k, i));
        }
        while !took.is_empty() && !movable(r, j, &took) {
            took.remove(0);
        }
        if took.is_empty() {
            j += 1;
            continue;
        }
        // move them in (the instructions removed from the last)
        let mut trees: Vec<(usize, Tree)> = Vec::new();
        for &(k, i) in took.iter().rev() {
            let Op::Map(t) = r.insts.remove(i).op else { unreachable!() };
            trees.push((k, t));
        }
        let j2 = j - took.len();
        let Op::Join(ps) = &mut r.insts[j2].op else { unreachable!() };
        for (k, t) in trees {
            ps[k] = Piece::Map(t);
        }
        j = j2 + 1;
    }
}

/// Whether the maps `took` (instructions before the join at `j`) can run
/// at the join (see [`into_joins`]).
fn movable(r: &Region, j: usize, took: &[(usize, usize)]) -> bool {
    let first = took[0].1;
    let mut stops = false;
    for (x, inst) in r.insts.iter().enumerate().take(j).skip(first + 1) {
        if took.iter().any(|t| t.1 == x) {
            continue;
        }
        match kind(&inst.op) {
            Kind::Quiet => {}
            Kind::Stops => stops = true,
            Kind::Loud => return false,
        }
    }
    let loud = took.iter().any(|t| matches!(&r.insts[t.1].op, Op::Map(m) if !tree_silent(m)));
    !loud || (took.len() == 1 && !stops)
}

/// What an operation may do besides giving its value.
enum Kind {
    /// nothing: it neither fails nor has an effect
    Quiet,
    /// it may stop the program, nothing else
    Stops,
    /// anything (a call)
    Loud,
}

fn kind(op: &Op) -> Kind {
    match op {
        Op::Int(_) | Op::Float(_) | Op::Bool(_) | Op::Unit | Op::Null | Op::Param(_) | Op::Un(..) | Op::Make(_) | Op::Get(..) | Op::Pack { .. } | Op::Len(_) | Op::Share(_) | Op::Part(..) | Op::Drop(_) | Op::Record { .. } | Op::Field { .. } | Op::Tag(_) | Op::IsOk(_) => Kind::Quiet,
        Op::Bin(b, ..) if !matches!(b, BinOp::Div | BinOp::Mod | BinOp::IntDiv) => Kind::Quiet,
        Op::Bin(..) | Op::Check(..) | Op::Convert(_) | Op::Index(..) | Op::GetAt(..) => Kind::Stops,
        Op::Join(ps) if ps.iter().all(|p| !matches!(p, Piece::Map(m) if !tree_silent(m))) => Kind::Stops,
        Op::Map(t) | Op::Reduce(_, t, _) if tree_silent(t) => Kind::Stops,
        // (a bit segment's value checked to fit: `if bad { panic(…) }`)
        Op::Embed { expr, uses, lazies, .. } if lazies.is_empty() && syntax_silent(*expr, uses) => Kind::Stops,
        _ => Kind::Loud,
    }
}

/// A map with no effect but stopping the program: computed in the IR's own
/// terms, or by the old path's engine from syntax that calls nothing.
fn tree_silent(t: &Tree) -> bool {
    match t {
        Tree::Ast { expr, uses, lazies, .. } => lazies.is_empty() && syntax_silent(*expr, uses),
        Tree::Bin(_, a, b) => tree_silent(a) && tree_silent(b),
        Tree::Un(_, a) | Tree::Narrow(_, a) => tree_silent(a),
        _ => true,
    }
}

/// Syntax that calls nothing but `panic`, every name in it one of `uses`
/// or a lambda's parameter (no function named, given or called).
fn syntax_silent(e: *const mimic_syntax::ast::Expr, uses: &[(String, Val, Ty)]) -> bool {
    use mimic_syntax::ast::ExprKind;
    // SAFETY: the syntax tree outlives the compile
    let e = unsafe { &*e };
    let mut known: Vec<&str> = uses.iter().map(|u| u.0.as_str()).collect();
    known.push("panic");
    let mut params: Vec<String> = Vec::new();
    e.walk(&mut |x| {
        if let ExprKind::Lambda { params: ps, .. } = &x.kind {
            params.extend(ps.iter().cloned());
        }
    });
    let mut ok = true;
    e.walk(&mut |x| match &x.kind {
        ExprKind::Call { callee, .. } if !matches!(&callee.kind, ExprKind::Path(p) if p.len() == 1 && p[0] == "panic") => ok = false,
        ExprKind::Path(p) if p.len() != 1 || !(known.contains(&p[0].as_str()) || params.contains(&p[0])) => ok = false,
        _ => {}
    });
    ok
}

/// How many operations a tree is.
fn size(t: &Tree) -> usize {
    match t {
        Tree::Bin(_, a, b) => 1 + size(a) + size(b),
        Tree::Un(_, a) | Tree::Narrow(_, a) => 1 + size(a),
        _ => 1,
    }
}

/// The lists a tree reads element by element.
fn leaf_vals(t: &Tree, out: &mut Vec<Val>) {
    match t {
        Tree::Leaf(v, _) => out.push(*v),
        Tree::Bin(_, a, b) => {
            leaf_vals(a, out);
            leaf_vals(b, out);
        }
        Tree::Un(_, a) | Tree::Narrow(_, a) => leaf_vals(a, out),
        _ => {}
    }
}

fn replace_leaf(t: &mut Tree, v: Val, with: &Tree) {
    match t {
        Tree::Leaf(w, _) if *w == v => *t = with.clone(),
        Tree::Bin(_, a, b) => {
            replace_leaf(a, v, with);
            replace_leaf(b, v, with);
        }
        Tree::Un(_, a) | Tree::Narrow(_, a) => replace_leaf(a, v, with),
        _ => {}
    }
}

/// How many times each value is read (a region's result counts as a read).
fn count(r: &Region, uses: &mut [u32]) {
    let bump = |v: Val, uses: &mut [u32]| {
        if let Some(n) = uses.get_mut(v.0 as usize) {
            *n += 1;
        }
    };
    for i in &r.insts {
        for a in i.op.operands() {
            bump(a, uses);
        }
        for g in i.op.regions() {
            count(g, uses);
        }
    }
    if let Some(v) = r.result {
        bump(v, uses);
    }
}

#[cfg(test)]
mod tests {
    use crate::{Function, Inst, Op, Region, Tree, Ty, Val};
    use mimic_check::types::{El, Ty as C};
    use mimic_syntax::ast::BinOp;
    use mimic_syntax::glyphs::Prim;

    fn inst(dst: u32, ty: Ty, op: Op) -> Inst {
        Inst { dst: Val(dst), ty, op, span: Default::default() }
    }

    fn list() -> Ty {
        Ty::List(C::Arr(El::I64, 0))
    }

    fn func(insts: Vec<Inst>, result: u32) -> Function {
        Function { name: "t".into(), params: vec![("n".into(), Ty::I64)], ret: Ty::I64, body: Region { insts, result: Some(Val(result)) }, values: 10, inlined: Vec::new(), stack: Vec::new(), ret_block: None }
    }

    #[test]
    fn a_map_read_once_moves_into_its_reader() {
        // %1 = map ⍳%0 × 2; %2 = reduce Sum %1[i]
        let mut f = func(
            vec![
                inst(0, Ty::I64, Op::Param(0)),
                inst(1, list(), Op::Map(Tree::Bin(BinOp::Mul, Box::new(Tree::Iota(Val(0))), Box::new(Tree::Int(2))))),
                inst(2, Ty::I64, Op::Reduce(Prim::Sum, Tree::Leaf(Val(1), El::I64), El::I64)),
            ],
            2,
        );
        super::function(&mut f);
        assert_eq!(f.body.insts.len(), 2);
        let Op::Reduce(_, Tree::Bin(BinOp::Mul, a, _), _) = &f.body.insts[1].op else { panic!("not fused: {:?}", f.body.insts[1].op) };
        assert!(matches!(**a, Tree::Iota(Val(0))));
    }

    #[test]
    fn a_small_map_read_twice_is_computed_twice() {
        let mut f = func(
            vec![
                inst(0, Ty::I64, Op::Param(0)),
                inst(1, list(), Op::Map(Tree::Iota(Val(0)))),
                inst(2, Ty::I64, Op::Reduce(Prim::Sum, Tree::Bin(BinOp::Mul, Box::new(Tree::Leaf(Val(1), El::I64)), Box::new(Tree::Leaf(Val(1), El::I64))), El::I64)),
            ],
            2,
        );
        super::function(&mut f);
        assert_eq!(f.body.insts.len(), 2);
    }

    #[test]
    fn a_map_also_read_otherwise_is_built() {
        // %1 = map ⍳%0; %2 = reduce Sum %1[i]; %3 = len %1
        let mut f = func(
            vec![
                inst(0, Ty::I64, Op::Param(0)),
                inst(1, list(), Op::Map(Tree::Iota(Val(0)))),
                inst(2, Ty::I64, Op::Reduce(Prim::Sum, Tree::Leaf(Val(1), El::I64), El::I64)),
                inst(3, Ty::I64, Op::Len(Val(1))),
                inst(4, Ty::I64, Op::Bin(BinOp::Add, Val(2), Val(3))),
            ],
            4,
        );
        super::function(&mut f);
        assert_eq!(f.body.insts.len(), 5);
    }

    #[test]
    fn a_map_read_by_a_join_alone_is_written_into_it() {
        // %1 = map ⍳%0 × 2; %2 = 7; %3 = join %2, %1, %2
        let mut f = func(
            vec![
                inst(0, Ty::I64, Op::Param(0)),
                inst(1, list(), Op::Map(Tree::Bin(BinOp::Mul, Box::new(Tree::Iota(Val(0))), Box::new(Tree::Int(2))))),
                inst(2, Ty::I64, Op::Int(7)),
                inst(3, list(), Op::Join(vec![crate::Piece::Num(Val(2)), crate::Piece::Whole(Val(1)), crate::Piece::Num(Val(2))])),
            ],
            3,
        );
        super::function(&mut f);
        assert_eq!(f.body.insts.len(), 3);
        assert!(matches!(&f.body.insts[2].op, Op::Join(ps) if matches!(ps[1], crate::Piece::Map(_))));
    }

    #[test]
    fn a_map_with_a_call_between_stays() {
        // %1 = map ⍳%0; %2 = call; %3 = join [%2], %1
        let mut f = func(
            vec![
                inst(0, Ty::I64, Op::Param(0)),
                inst(1, list(), Op::Map(Tree::Iota(Val(0)))),
                inst(2, Ty::I64, Op::Call { site: 0, callee: 0, args: vec![], takes: vec![], moves: vec![], ctx: 0, views: Vec::new() }),
                inst(3, list(), Op::Join(vec![crate::Piece::Num(Val(2)), crate::Piece::Whole(Val(1))])),
            ],
            3,
        );
        super::function(&mut f);
        assert_eq!(f.body.insts.len(), 4);
    }

    #[test]
    fn a_big_map_read_twice_is_built() {
        let big = (0..9).fold(Tree::Iota(Val(0)), |t, k| Tree::Bin(BinOp::Add, Box::new(t), Box::new(Tree::Int(k))));
        let mut f = func(
            vec![
                inst(0, Ty::I64, Op::Param(0)),
                inst(1, list(), Op::Map(big)),
                inst(2, Ty::I64, Op::Reduce(Prim::Sum, Tree::Bin(BinOp::Mul, Box::new(Tree::Leaf(Val(1), El::I64)), Box::new(Tree::Leaf(Val(1), El::I64))), El::I64)),
            ],
            2,
        );
        super::function(&mut f);
        assert_eq!(f.body.insts.len(), 3);
    }
}

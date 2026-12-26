//! `∘.` (outer product), `∙` (inner product), `⍤` (rank) and `⌹` (solve):
//! their argument checks and result types while types are inferred, and
//! their lowering, after, into calls of the standard library's `__glyph_*`
//! functions (or into the primitives they amount to: `a +∙× b` of two
//! vectors is `+/ (a × b)`, of two matrices made by `⥊` it is `a ⊠ b`).
//!
//! Shapes: a vector is a list of numbers (`[f64]`), a matrix a list of
//! lists of numbers (`[[f64]]`: one list a row) or a matrix the runtime
//! knows the shape of (`⥊`, `⍉`, `⊠`: `[f64 × _ × _]`, or a dynamic type;
//! lowered as the runtime's, its result typed when its type is known).

use crate::types::{El, Ty, no_lens, rows_id, rows_of, shape_dims, shaped_ty, show};
use crate::Program;
use mimic_syntax::ast::*;
use mimic_syntax::glyphs::Prim;
use mimic_syntax::Span;

/// What an argument is, as far as types tell.
#[derive(Clone, Copy, PartialEq)]
enum Shape {
    /// numbers (or truth values), with the length when known (else 0)
    Vec(El, u32),
    /// rows of numbers (their lengths are not in the type)
    Mat(El),
    /// not known until the program runs
    Unknown,
    /// known, and neither (a number, a text, a record)
    Other,
}

fn num(e: El) -> bool {
    matches!(e, El::I64 | El::F64 | El::I32 | El::F32 | El::U8 | El::Bool | El::C64 | El::C128 | El::Int(_))
}

fn shape(t: Ty) -> Shape {
    match t {
        Ty::Arr(El::Rows(r), _) => match rows_of(r) {
            Ty::Arr(e, _) if num(e) => Shape::Mat(e),
            Ty::Arr(El::Dyn, _) | Ty::Dyn => Shape::Unknown,
            _ => Shape::Other,
        },
        Ty::Arr(e, n) if num(e) => Shape::Vec(e, n),
        // (a matrix made by `⥊`: its shape is the runtime's)
        Ty::Dyn | Ty::Never | Ty::Arr(El::Dyn, _) | Ty::Shaped(..) => Shape::Unknown,
        _ => Shape::Other,
    }
}

/// A list a function can be applied over: any list (numbers, texts,
/// records), or not known.
fn listish(t: Ty) -> bool {
    matches!(t, Ty::Arr(..) | Ty::Shaped(..) | Ty::Dyn | Ty::Never) && t != Ty::Arr(El::Char, 0)
}

fn float(e: El) -> bool {
    matches!(e, El::F64 | El::F32)
}

/// The element `x op y` gives, for numbers of elements `a` and `b`, when
/// it is plain (arithmetic, comparison, maximum and minimum).
fn op_el(op: BinOp, a: El, b: El) -> Option<El> {
    use BinOp::*;
    // complex numbers: + - × ÷, == and ≠ (no order)
    if matches!(a, El::C64 | El::C128) || matches!(b, El::C64 | El::C128) {
        return match op {
            Eq | Ne => Some(El::Bool),
            Add | Sub | Mul | Div => Some(if a == El::C64 && b == El::C64 { El::C64 } else { El::C128 }),
            _ => None,
        };
    }
    match op {
        Eq | Ne | Lt | Le | Gt | Ge => Some(El::Bool),
        Div => Some(El::F64),
        Add | Sub | Mul | Max | Min if float(a) || float(b) => Some(El::F64),
        Add | Sub | Mul | Max | Min => Some(El::I64),
        _ => None,
    }
}

fn rows(e: El) -> Ty {
    Ty::Arr(El::Rows(rows_id(Ty::Arr(e, 0))), 0)
}

fn opref(e: &Expr) -> Option<BinOp> {
    match e.kind {
        ExprKind::OpRef(op) => Some(op),
        _ => None,
    }
}

/// The rank of a list whose type is known: 1, 2 for a list of lists, …
/// (a matrix made by `⥊` is lowered as the runtime's: its cells are the runtime's).
fn list_rank(t: Ty) -> Option<i64> {
    match t {
        Ty::Arr(El::Rows(x), _) => list_rank(rows_of(x)).map(|r| r + 1),
        Ty::Arr(El::Dyn | El::Char, _) => None,
        Ty::Arr(..) => Some(1),
        _ => None,
    }
}

/// The rank of the cells `⍤ k` takes from an array of rank `r`: a
/// negative `k` counts down from `r`, and it is at most `r`.
fn cell_rank(r: i64, k: i64) -> i64 {
    if k < 0 { (r + k).max(0) } else { k.min(r) }
}

/// `k` of `m ⍤ k` when written as a number.
fn literal(e: &Expr) -> Option<i64> {
    match e.kind {
        ExprKind::Int(k) => Some(k),
        ExprKind::Unary { op: UnOp::Neg, ref expr } => match expr.kind {
            ExprKind::Int(k) => Some(-k),
            _ => None,
        },
        _ => None,
    }
}

/// What the glyph says about arguments it cannot take, before the program
/// runs: the argument's position and the message.
pub fn arg_error(p: &Program, prim: Prim, args: &[Expr], tys: &[Ty]) -> Option<(usize, String)> {
    let info = prim.info();
    let name = format!("`{}` ({})", info.glyph, info.word);
    let t = |i: usize| tys.get(i).copied().unwrap_or(Ty::Dyn);
    match prim {
        Prim::Outer => {
            for i in [0, 2] {
                if !listish(t(i)) {
                    return Some((i, format!("{name} pairs the elements of two lists, not {}", show(p, t(i)))));
                }
            }
            None
        }
        Prim::Inner => {
            let (a, b) = (shape(t(0)), shape(t(3)));
            for (i, s) in [(0, a), (3, b)] {
                if s == Shape::Other {
                    return Some((i, format!("{name} takes vectors (lists of numbers) and matrices (lists of rows), not {}", show(p, t(i)))));
                }
            }
            // (a list of rows carries no lengths in its type: a matrix's
            // shape is checked when the program runs)
            match (a, b) {
                (Shape::Vec(_, n), Shape::Vec(_, m)) if n > 0 && m > 0 && n != m => Some((3, format!("{name}: the vectors' lengths differ ({n} and {m})"))),
                _ => None,
            }
        }
        Prim::Rank => {
            if !(t(1).is_int() || matches!(t(1), Ty::Dyn | Ty::Never)) {
                return Some((1, format!("{name} takes a whole number on its right (the rank of the cells: `m ⍤ 1`, its rows), not {}", show(p, t(1)))));
            }
            if !listish(t(0)) {
                return Some((0, format!("{name} takes the cells of a list or a matrix, not of {}", show(p, t(0)))));
            }
            if list_rank(t(0)).is_some() && args.get(1).and_then(literal).is_none() {
                return Some((1, format!("{name} of a list needs the rank written as a number (`m ⍤ 1`, the rows; `m ⍤ 0`, the elements)")));
            }
            None
        }
        Prim::Solve => {
            // `⌹ m`, or `b ⌹ m`
            let (mi, bi) = if tys.len() == 1 { (0, None) } else { (1, Some(0)) };
            if matches!(shape(t(mi)), Shape::Vec(..) | Shape::Other) {
                return Some((mi, format!("{name} needs a square matrix (a list of rows of numbers), not {}", show(p, t(mi)))));
            }
            if let Some(bi) = bi
                && shape(t(bi)) == Shape::Other
            {
                return Some((bi, format!("{name} solves for a vector or a matrix of right-hand sides, not {}", show(p, t(bi)))));
            }
            None
        }
        _ => None,
    }
}

/// The type of the glyph's result, from its arguments' (`tys`, one per
/// argument).
pub fn result_ty(prim: Prim, args: &[Expr], tys: &[Ty]) -> Ty {
    let t = |i: usize| tys.get(i).copied().unwrap_or(Ty::Dyn);
    // a matrix made by `⥊` (`[f64 × _ × _]`): the runtime's kernels, typed
    let matrix = |x: Ty| matches!(x, Ty::Shaped(d) if shape_dims(d).len() == 2);
    match prim {
        Prim::Solve if matrix(t(tys.len() - 1)) => {
            let Ty::Shaped(d) = t(tys.len() - 1) else { unreachable!() };
            if tys.len() == 1 {
                return shaped_ty(El::F64, &shape_dims(d));
            }
            return match t(0) {
                Ty::Shaped(e) if shape_dims(e).len() == 2 => shaped_ty(El::F64, &shape_dims(e)),
                Ty::Arr(e, _) if num(e) => Ty::Arr(El::F64, 0),
                _ => Ty::Dyn,
            };
        }
        Prim::Inner if (matrix(t(0)) || matrix(t(3))) && args.get(1).and_then(opref) == Some(BinOp::Add) && args.get(2).and_then(opref) == Some(BinOp::Mul) => {
            return crate::types::shaped_prim(Prim::MatMul, t(0), t(3)).unwrap_or(Ty::Dyn);
        }
        _ => {}
    }
    match prim {
        Prim::Outer => match (shape(t(0)), args.get(1).and_then(opref), shape(t(2))) {
            (Shape::Vec(a, _), Some(op), Shape::Vec(b, _)) => op_el(op, a, b).map(rows).unwrap_or(Ty::Dyn),
            _ => Ty::Dyn,
        },
        Prim::Inner => {
            let (f, g) = (args.get(1).and_then(opref), args.get(2).and_then(opref));
            let el = match (f, g, shape(t(0)), shape(t(3))) {
                (Some(BinOp::Add | BinOp::Mul | BinOp::Max | BinOp::Min), Some(g), Shape::Vec(a, _) | Shape::Mat(a), Shape::Vec(b, _) | Shape::Mat(b)) => match op_el(g, a, b) {
                    Some(El::Bool) | None => return Ty::Dyn,
                    Some(e) => e,
                },
                _ => return Ty::Dyn,
            };
            match (shape(t(0)), shape(t(3))) {
                (Shape::Vec(..), Shape::Vec(..)) => Ty::of_el(el),
                (Shape::Mat(..), Shape::Mat(..)) => rows(el),
                _ => Ty::Arr(el, 0),
            }
        }
        Prim::Rank => match (list_rank(t(0)), args.get(1).and_then(literal)) {
            (Some(r), Some(k)) => match cell_rank(r, k) {
                // one cell, the whole list
                c if c == r => Ty::Arr(El::Rows(rows_id(no_lens(t(0)))), 0),
                // (each flatten takes one level of lists away)
                c => (c..r - 1).fold(t(0), |t, _| match t {
                    Ty::Arr(El::Rows(x), _) => match rows_of(x) {
                        Ty::Arr(e, _) => Ty::Arr(e, 0),
                        _ => Ty::Dyn,
                    },
                    _ => Ty::Dyn,
                }),
            },
            _ => Ty::Dyn,
        },
        Prim::Solve => {
            let b = if tys.len() == 1 { Shape::Mat(El::F64) } else { shape(t(0)) };
            match (shape(t(tys.len() - 1)), b) {
                (Shape::Mat(..), Shape::Vec(..)) => Ty::Arr(El::F64, 0),
                (Shape::Mat(..), Shape::Mat(..)) => rows(El::F64),
                _ => Ty::Dyn,
            }
        }
        _ => Ty::Dyn,
    }
}

fn mk(kind: ExprKind, span: Span) -> Expr {
    Expr { kind, span }
}

fn call(name: &str, args: Vec<Expr>, span: Span) -> Expr {
    mk(ExprKind::Call { callee: Box::new(mk(ExprKind::Path(vec![name.to_string()]), span)), args }, span)
}

fn var(name: &str, span: Span) -> Expr {
    mk(ExprKind::Path(vec![name.to_string()]), span)
}

fn bin(op: BinOp, l: Expr, r: Expr, span: Span) -> Expr {
    mk(ExprKind::Binary { op, lhs: Box::new(l), rhs: Box::new(r) }, span)
}

/// `(a, b) => a op b`
fn op_lambda(op: BinOp, span: Span) -> Expr {
    let body = bin(op, var("__a", span), var("__b", span), span);
    mk(ExprKind::Lambda { params: vec!["__a".into(), "__b".into()], body: Box::new(body) }, span)
}

/// A function argument as a function value: an operator as its lambda (so
/// the call is compiled for it, as a lambda given is).
fn fn_value(f: Expr) -> Expr {
    match f.kind {
        ExprKind::OpRef(op) => op_lambda(op, f.span),
        _ => f,
    }
}

/// `f/ xs` for the reductions the language has (`+/ ×/ ⌈/ ⌊/`, `all`,
/// `any`), else a fold of `xs` by `f`, left to right (`gather`).
fn reduce(f: Expr, xs: Expr, span: Span) -> Expr {
    let p = match opref(&f) {
        Some(BinOp::Add) => Some(Prim::Sum),
        Some(BinOp::Mul) => Some(Prim::Product),
        Some(BinOp::Max) => Some(Prim::Maximum),
        Some(BinOp::Min) => Some(Prim::Minimum),
        Some(BinOp::And) => return call("all", vec![xs], span),
        Some(BinOp::Or) => return call("any", vec![xs], span),
        _ => None,
    };
    match p {
        Some(p) => mk(ExprKind::Prim { prim: p, args: vec![xs] }, span),
        None => mk(ExprKind::Prim { prim: Prim::Gather, args: vec![xs, f] }, span),
    }
}

/// Operators that act element by element on two vectors, or a number and
/// a vector, of numbers.
fn elementwise(op: BinOp) -> bool {
    use BinOp::*;
    matches!(op, Add | Sub | Mul | Div | Max | Min)
}

/// The glyph as the calls and primitives it amounts to. `args` are the
/// glyph's arguments, `tys` their types (one per argument).
pub fn lower(prim: Prim, mut args: Vec<Expr>, tys: &[Ty], span: Span) -> ExprKind {
    let t = |i: usize| tys.get(i).copied().unwrap_or(Ty::Dyn);
    match prim {
        // xs ∘.f ys
        Prim::Outer => {
            let ys = args.pop().unwrap();
            let f = args.pop().unwrap();
            let xs = args.pop().unwrap();
            // an operator on numbers: each row one vector operation (`x × ys`)
            let row = matches!(shape(t(2)), Shape::Vec(..)) && opref(&f).is_some_and(|op| elementwise(op) || op_el(op, El::I64, El::I64) == Some(El::Bool));
            let name = if row { "__glyph_outer_rows" } else { "__glyph_outer" };
            call(name, vec![xs, fn_value(f), ys], span).kind
        }
        // a f∙g b
        Prim::Inner => {
            let b = args.pop().unwrap();
            let g = args.pop().unwrap();
            let f = args.pop().unwrap();
            let a = args.pop().unwrap();
            inner(a, f, g, b, shape(t(0)), shape(t(3)), span).kind
        }
        // m ⍤ k
        Prim::Rank => {
            let k = args.pop().unwrap();
            let m = args.pop().unwrap();
            match (list_rank(t(0)), literal(&k)) {
                (Some(r), Some(k)) => match cell_rank(r, k) {
                    c if c == r => ExprKind::Array(vec![m]),
                    // the major cells of a list (of lists) are its elements;
                    // smaller ones, those of its elements, one flatten a level
                    c => (c..r - 1).fold(m, |m, _| call("flatten", vec![m], span)).kind,
                },
                _ => call("__glyph_cells", vec![m, k], span).kind,
            }
        }
        // b ⌹ m, ⌹ m
        Prim::Solve => {
            let typed = |s: Shape| matches!(s, Shape::Mat(..));
            if args.len() == 1 {
                let m = args.pop().unwrap();
                let name = if typed(shape(t(0))) { "__glyph_inverse" } else { "__glyph_inverse_dyn" };
                return call(name, vec![m], span).kind;
            }
            let m = args.pop().unwrap();
            let b = args.pop().unwrap();
            let name = match (shape(t(1)), shape(t(0))) {
                (Shape::Mat(..), Shape::Vec(..)) => "__glyph_solve",
                (Shape::Mat(..), Shape::Mat(..)) => "__glyph_solve_many",
                // a vector of right-hand sides: a vector, whatever the matrix
                (_, Shape::Vec(..)) => "__glyph_solve_vec",
                _ => "__glyph_solve_dyn",
            };
            call(name, vec![m, b], span).kind
        }
        _ => unreachable!("{prim:?} is not a product"),
    }
}

fn inner(a: Expr, f: Expr, g: Expr, b: Expr, sa: Shape, sb: Shape, span: Span) -> Expr {
    let (fo, go) = (opref(&f), opref(&g));
    let sum_of_products = fo == Some(BinOp::Add) && go == Some(BinOp::Mul);
    // both operators acting on whole rows (`acc + x × row`)
    let row_ops = fo.is_some_and(|op| matches!(op, BinOp::Add | BinOp::Mul | BinOp::Max | BinOp::Min)) && go.is_some_and(elementwise);
    match (sa, sb) {
        // two vectors: f/ (a g b)
        (Shape::Vec(..), Shape::Vec(..)) => {
            let pairs = match go {
                Some(op) => bin(op, a, b, span),
                None => call("__glyph_zip_with", vec![a, g, b], span),
            };
            reduce(f, pairs, span)
        }
        (Shape::Mat(..), Shape::Mat(..)) if sum_of_products => call("__glyph_matmul_rows", vec![a, b], span),
        // one lambda a step, `acc f (x g row)`: one loop over the row, not two
        (Shape::Mat(..), Shape::Mat(..)) if row_ops => {
            let (fo, go) = (fo.unwrap(), go.unwrap());
            let lam = |ps: &[&str], body: Expr| mk(ExprKind::Lambda { params: ps.iter().map(|p| p.to_string()).collect(), body: Box::new(body) }, span);
            let first = lam(&["__x", "__row"], bin(go, var("__x", span), var("__row", span), span));
            let step = lam(&["__acc", "__x", "__row"], bin(fo, var("__acc", span), bin(go, var("__x", span), var("__row", span), span), span));
            call("__glyph_inner_rows_op", vec![a, first, step, b], span)
        }
        (Shape::Mat(..), Shape::Mat(..)) => call("__glyph_inner_rows", vec![a, fn_value(f), fn_value(g), b], span),
        // a matrix and a vector: each row's inner product with it
        (Shape::Mat(..), Shape::Vec(..)) => {
            let body = inner(var("__row", span), f, g, var("__v", span), Shape::Vec(El::Dyn, 0), Shape::Vec(El::Dyn, 0), span);
            let h = mk(ExprKind::Lambda { params: vec!["__row".into(), "__v".into()], body: Box::new(body) }, span);
            call("__glyph_inner_rows_vec", vec![a, h, b], span)
        }
        // a vector and a matrix: the vector as a matrix of one row
        (Shape::Vec(..), Shape::Mat(..)) => {
            let one = mk(ExprKind::Array(vec![a]), span);
            let m = inner(one, f, g, b, Shape::Mat(El::Dyn), sb, span);
            mk(ExprKind::Index { base: Box::new(m), index: Box::new(mk(ExprKind::Int(0), span)) }, span)
        }
        // shapes known when the program runs: a product of matrices made by
        // `⥊` is `⊠` (lists of lists made into such matrices first)
        _ if sum_of_products => {
            let as_matrix = |x: Expr, s: Shape| if matches!(s, Shape::Mat(..)) { call("__glyph_matrix", vec![x], span) } else { x };
            mk(ExprKind::Prim { prim: Prim::MatMul, args: vec![as_matrix(a, sa), as_matrix(b, sb)] }, span)
        }
        _ => call("__glyph_inner_dyn", vec![a, fn_value(f), fn_value(g), b], span),
    }
}

//! Names for tuple types: `type V = (i64, i64)`, `type Pair[A, B] = (A, B)`.
//!
//! A name for a tuple type is written out where it is used, before anything
//! else reads the file: in its own module and the modules inside it, every
//! `V` in a type (parameters, results, `let`s, fields, variants, type
//! arguments) becomes the tuple. Nothing after the parser sees the name.

use crate::ast::*;
use crate::codes as C;
use crate::{Diag, Span};

#[derive(Clone, Debug)]
pub struct Alias {
    pub name: String,
    pub params: Vec<String>,
    pub ty: Type,
    pub span: Span,
}

/// Write every alias of `aliases` out in `items` (nested modules included).
pub fn expand(items: &mut [Item], aliases: &[Alias]) -> Result<(), Diag> {
    for (i, a) in aliases.iter().enumerate() {
        if aliases[..i].iter().any(|b| b.name == a.name) {
            return Err(Diag::new(&C::DUPLICATE_DEFINITION, format!("`{}` is already defined in this module", a.name), a.span));
        }
        let taken = items.iter().any(|it| match it {
            Item::Type(t) => t.name == a.name,
            _ => false,
        });
        if taken {
            return Err(Diag::new(&C::DUPLICATE_DEFINITION, format!("`{}` is already defined in this module", a.name), a.span));
        }
    }
    let mut err = None;
    items_types(items, &[], &mut |t, skip| {
        if err.is_none()
            && let Err(d) = subst(t, aliases, skip, 0)
        {
            err = Some(d);
        }
    });
    err.map_or(Ok(()), Err)
}

/// Replace the aliases in `t`, not the names in `skip` (type parameters).
fn subst(t: &mut Type, aliases: &[Alias], skip: &[String], depth: usize) -> Result<(), Diag> {
    let found = match t {
        Type::Named(n, s) | Type::App(n, _, s) if !skip.contains(n) => aliases.iter().find(|a| a.name == *n).map(|a| (a, *s)),
        _ => None,
    };
    if let Some((a, at)) = found {
        if depth > 32 {
            return Err(Diag::new(&C::UNKNOWN_TYPE, format!("the tuple type `{}` holds itself", a.name), a.span));
        }
        let args: Vec<Type> = match t {
            Type::App(_, args, _) => std::mem::take(args),
            _ => Vec::new(),
        };
        if args.len() != a.params.len() {
            return Err(Diag::new(&C::UNKNOWN_TYPE, format!("`{}` takes {} type argument(s), got {}", a.name, a.params.len(), args.len()), at));
        }
        let mut body = a.ty.clone();
        if !a.params.is_empty() {
            bind(&mut body, &a.params, &args);
        }
        subst(&mut body, aliases, skip, depth + 1)?;
        *t = body;
        return Ok(());
    }
    match t {
        Type::Named(..) => Ok(()),
        Type::App(_, ts, _) | Type::Tuple(ts, _) => ts.iter_mut().try_for_each(|x| subst(x, aliases, skip, depth)),
        Type::Array(x, _) | Type::Sized(x, _, _) | Type::Shaped(x, _, _) | Type::Ptr(x, _) => subst(x, aliases, skip, depth),
        Type::Map(k, v, _) => {
            subst(k, aliases, skip, depth)?;
            subst(v, aliases, skip, depth)
        }
        Type::Fn(ps, r, _) => {
            ps.iter_mut().try_for_each(|x| subst(x, aliases, skip, depth))?;
            r.as_deref_mut().map_or(Ok(()), |x| subst(x, aliases, skip, depth))
        }
    }
}

/// An alias's parameters given their arguments.
fn bind(t: &mut Type, params: &[String], args: &[Type]) {
    match t {
        Type::Named(n, _) => {
            if let Some(i) = params.iter().position(|p| p == n) {
                *t = args[i].clone();
            }
        }
        Type::App(_, ts, _) | Type::Tuple(ts, _) => ts.iter_mut().for_each(|x| bind(x, params, args)),
        Type::Array(x, _) | Type::Sized(x, _, _) | Type::Shaped(x, _, _) | Type::Ptr(x, _) => bind(x, params, args),
        Type::Map(k, v, _) => {
            bind(k, params, args);
            bind(v, params, args);
        }
        Type::Fn(ps, r, _) => {
            ps.iter_mut().for_each(|x| bind(x, params, args));
            if let Some(x) = r {
                bind(x, params, args);
            }
        }
    }
}

/// Every type written in `items`, with the type parameters in scope there.
fn items_types(items: &mut [Item], outer: &[String], f: &mut dyn FnMut(&mut Type, &[String])) {
    for it in items {
        match it {
            Item::Module(m) => items_types(&mut m.items, outer, f),
            Item::Type(t) => {
                let skip: Vec<String> = outer.iter().chain(&t.params).cloned().collect();
                match &mut t.kind {
                    TypeKind::Record(fs) => fs.iter_mut().for_each(|(_, x, _)| f(x, &skip)),
                    TypeKind::Union(vs) => vs.iter_mut().for_each(|v| v.fields.iter_mut().for_each(|x| f(x, &skip))),
                }
            }
            Item::Fn(d) => {
                let skip: Vec<String> = outer.iter().chain(&d.type_params).cloned().collect();
                for p in &mut d.params {
                    if let Some(x) = &mut p.ty {
                        f(x, &skip);
                    }
                }
                if let Some(x) = &mut d.ret {
                    f(x, &skip);
                }
                block_types(&mut d.body, &mut |x| f(x, &skip));
                for e in d.requires.iter_mut().chain(&mut d.ensures) {
                    expr_types(e, &mut |x| f(x, &skip));
                }
            }
            Item::Extern(b) => {
                for d in &mut b.fns {
                    let skip: Vec<String> = outer.iter().chain(&d.type_params).cloned().collect();
                    d.params.iter_mut().for_each(|(_, x)| f(x, &skip));
                    if let Some(x) = &mut d.ret {
                        f(x, &skip);
                    }
                }
                for s in &mut b.structs {
                    s.fields.iter_mut().for_each(|(_, x)| f(x, outer));
                }
            }
            Item::Use(_) => {}
        }
    }
}

/// The types of a block's own statements (`let x: T`), and of those of the
/// blocks inside its loops and `let … else`.
fn stmt_types(b: &mut Block, f: &mut dyn FnMut(&mut Type)) {
    for s in &mut b.stmts {
        match s {
            Stmt::Let { ty: Some(t), .. } => f(t),
            Stmt::LetElse { ty, els, .. } => {
                if let Some(t) = ty {
                    f(t);
                }
                stmt_types(els, f);
            }
            Stmt::While { body, .. } => stmt_types(body, f),
            _ => {}
        }
    }
}

fn block_types(b: &mut Block, f: &mut dyn FnMut(&mut Type)) {
    stmt_types(b, f);
    b.walk_mut(&mut |e| inner_types(e, f));
}

fn expr_types(e: &mut Expr, f: &mut dyn FnMut(&mut Type)) {
    e.walk_mut(&mut |e| inner_types(e, f));
}

/// The types an expression holds itself (not its children's: the walk
/// visits those).
fn inner_types(e: &mut Expr, f: &mut dyn FnMut(&mut Type)) {
    match &mut e.kind {
        ExprKind::TypeArg(t) => f(t),
        ExprKind::Block(b) | ExprKind::Unsafe(b) | ExprKind::If { then: b, .. } | ExprKind::Arms { body: b, .. } => stmt_types(b, f),
        _ => {}
    }
}

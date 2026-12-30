//! A parsed file as bytes and back: the compiler keeps the prelude's parse
//! on disk, made once per compiler version, so a build reads it instead of
//! parsing 120 KB of Mimic again.
//!
//! The format is private to one build of the compiler (the cache is keyed by
//! it): no versioning inside, only a check that the bytes read back whole.

use crate::Span;
use crate::ast::*;
use crate::glyphs::{PRIMS, Prim};

/// Bytes of `file`.
pub fn encode(file: &File) -> Vec<u8> {
    let mut w = Vec::with_capacity(1 << 20);
    w.extend_from_slice(MAGIC);
    file.put(&mut w);
    w
}

/// The file `encode` wrote, or `None` when the bytes are not one whole.
pub fn decode(bytes: &[u8]) -> Option<File> {
    let mut r = Reader { buf: bytes.strip_prefix(MAGIC)?, pos: 0 };
    let f = File::get(&mut r)?;
    (r.pos == r.buf.len()).then_some(f)
}

const MAGIC: &[u8] = b"mimic-ast\0";

struct Reader<'a> {
    buf: &'a [u8],
    pos: usize,
}

impl Reader<'_> {
    fn byte(&mut self) -> Option<u8> {
        let b = *self.buf.get(self.pos)?;
        self.pos += 1;
        Some(b)
    }

    fn bytes(&mut self, n: usize) -> Option<&[u8]> {
        let s = self.buf.get(self.pos..self.pos.checked_add(n)?)?;
        self.pos += n;
        Some(s)
    }
}

trait Store: Sized {
    fn put(&self, w: &mut Vec<u8>);
    fn get(r: &mut Reader) -> Option<Self>;
}

fn uint(w: &mut Vec<u8>, mut v: u64) {
    while v >= 0x80 {
        w.push(v as u8 | 0x80);
        v >>= 7;
    }
    w.push(v as u8);
}

fn get_uint(r: &mut Reader) -> Option<u64> {
    let mut v = 0u64;
    for shift in (0..64).step_by(7) {
        let b = r.byte()?;
        v |= ((b & 0x7f) as u64) << shift;
        if b < 0x80 {
            return Some(v);
        }
    }
    None
}

fn tag(r: &mut Reader) -> Option<u8> {
    r.byte()
}

impl Store for bool {
    fn put(&self, w: &mut Vec<u8>) {
        w.push(*self as u8);
    }
    fn get(r: &mut Reader) -> Option<Self> {
        match r.byte()? {
            0 => Some(false),
            1 => Some(true),
            _ => None,
        }
    }
}

impl Store for u64 {
    fn put(&self, w: &mut Vec<u8>) {
        uint(w, *self);
    }
    fn get(r: &mut Reader) -> Option<Self> {
        get_uint(r)
    }
}

impl Store for u32 {
    fn put(&self, w: &mut Vec<u8>) {
        uint(w, *self as u64);
    }
    fn get(r: &mut Reader) -> Option<Self> {
        get_uint(r)?.try_into().ok()
    }
}

impl Store for usize {
    fn put(&self, w: &mut Vec<u8>) {
        uint(w, *self as u64);
    }
    fn get(r: &mut Reader) -> Option<Self> {
        get_uint(r)?.try_into().ok()
    }
}

impl Store for i64 {
    fn put(&self, w: &mut Vec<u8>) {
        w.extend_from_slice(&self.to_le_bytes());
    }
    fn get(r: &mut Reader) -> Option<Self> {
        Some(i64::from_le_bytes(r.bytes(8)?.try_into().ok()?))
    }
}

impl Store for f64 {
    fn put(&self, w: &mut Vec<u8>) {
        w.extend_from_slice(&self.to_bits().to_le_bytes());
    }
    fn get(r: &mut Reader) -> Option<Self> {
        Some(f64::from_bits(u64::from_le_bytes(r.bytes(8)?.try_into().ok()?)))
    }
}

impl Store for String {
    fn put(&self, w: &mut Vec<u8>) {
        uint(w, self.len() as u64);
        w.extend_from_slice(self.as_bytes());
    }
    fn get(r: &mut Reader) -> Option<Self> {
        let n = usize::get(r)?;
        std::str::from_utf8(r.bytes(n)?).ok().map(str::to_string)
    }
}

impl<T: Store> Store for Vec<T> {
    fn put(&self, w: &mut Vec<u8>) {
        uint(w, self.len() as u64);
        self.iter().for_each(|x| x.put(w));
    }
    fn get(r: &mut Reader) -> Option<Self> {
        let n = usize::get(r)?;
        // (each element takes a byte at least: a length past the end is not believed)
        if n > r.buf.len() - r.pos {
            return None;
        }
        let mut v = Vec::with_capacity(n);
        for _ in 0..n {
            v.push(T::get(r)?);
        }
        Some(v)
    }
}

impl<T: Store> Store for Option<T> {
    fn put(&self, w: &mut Vec<u8>) {
        match self {
            None => w.push(0),
            Some(x) => {
                w.push(1);
                x.put(w);
            }
        }
    }
    fn get(r: &mut Reader) -> Option<Self> {
        match r.byte()? {
            0 => Some(None),
            1 => Some(Some(T::get(r)?)),
            _ => None,
        }
    }
}

impl<T: Store> Store for Box<T> {
    fn put(&self, w: &mut Vec<u8>) {
        (**self).put(w);
    }
    fn get(r: &mut Reader) -> Option<Self> {
        T::get(r).map(Box::new)
    }
}

impl<A: Store, B: Store> Store for (A, B) {
    fn put(&self, w: &mut Vec<u8>) {
        self.0.put(w);
        self.1.put(w);
    }
    fn get(r: &mut Reader) -> Option<Self> {
        Some((A::get(r)?, B::get(r)?))
    }
}

impl<A: Store, B: Store, C: Store> Store for (A, B, C) {
    fn put(&self, w: &mut Vec<u8>) {
        self.0.put(w);
        self.1.put(w);
        self.2.put(w);
    }
    fn get(r: &mut Reader) -> Option<Self> {
        Some((A::get(r)?, B::get(r)?, C::get(r)?))
    }
}

/// A struct stored field by field, in the order written.
macro_rules! record {
    ($t:ident { $($f:ident),* $(,)? }) => {
        impl Store for $t {
            fn put(&self, w: &mut Vec<u8>) {
                $(self.$f.put(w);)*
            }
            fn get(r: &mut Reader) -> Option<Self> {
                Some($t { $($f: Store::get(r)?),* })
            }
        }
    };
}

record!(Span { start, end, line, col });
record!(File { module });
record!(ModuleDecl { name, is_pub, items, span, full });
record!(FnDecl { name, type_params, is_pub, params, ret, body, export_c, requires, ensures, is_const, span });
record!(Param { name, ty, default, span });
record!(TypeDecl { name, params, is_pub, kind, span });
record!(Variant { name, fields, span });
record!(Arm { pat, guard, body, span });
record!(UseDecl { path, alias, span });
record!(ExternBlock { abi, trusted, effect, fns, includes, is_pub, alias, structs, span });
record!(CStruct { name, fields, span });
record!(ExternFn { name, is_pub, params, variadic, link_name, intrinsic, type_params, effects, overlap, sync, ret, span });
record!(Block { stmts, tail, span });
record!(Expr { kind, span });

impl Store for Item {
    fn put(&self, w: &mut Vec<u8>) {
        match self {
            Item::Type(x) => {
                w.push(0);
                x.put(w)
            }
            Item::Fn(x) => {
                w.push(1);
                x.put(w)
            }
            Item::Module(x) => {
                w.push(2);
                x.put(w)
            }
            Item::Use(x) => {
                w.push(3);
                x.put(w)
            }
            Item::Extern(x) => {
                w.push(4);
                x.put(w)
            }
        }
    }
    fn get(r: &mut Reader) -> Option<Self> {
        Some(match tag(r)? {
            0 => Item::Type(Store::get(r)?),
            1 => Item::Fn(Store::get(r)?),
            2 => Item::Module(Store::get(r)?),
            3 => Item::Use(Store::get(r)?),
            4 => Item::Extern(Store::get(r)?),
            _ => return None,
        })
    }
}

impl Store for TypeKind {
    fn put(&self, w: &mut Vec<u8>) {
        match self {
            TypeKind::Record(x) => {
                w.push(0);
                x.put(w)
            }
            TypeKind::Union(x) => {
                w.push(1);
                x.put(w)
            }
        }
    }
    fn get(r: &mut Reader) -> Option<Self> {
        Some(match tag(r)? {
            0 => TypeKind::Record(Store::get(r)?),
            1 => TypeKind::Union(Store::get(r)?),
            _ => return None,
        })
    }
}

impl Store for InterpPart {
    fn put(&self, w: &mut Vec<u8>) {
        match self {
            InterpPart::Text(x) => {
                w.push(0);
                x.put(w)
            }
            InterpPart::Expr(x) => {
                w.push(1);
                x.put(w)
            }
        }
    }
    fn get(r: &mut Reader) -> Option<Self> {
        Some(match tag(r)? {
            0 => InterpPart::Text(Store::get(r)?),
            1 => InterpPart::Expr(Store::get(r)?),
            _ => return None,
        })
    }
}

impl Store for RoutePart {
    fn put(&self, w: &mut Vec<u8>) {
        match self {
            RoutePart::Text(x) => {
                w.push(0);
                x.put(w)
            }
            RoutePart::Capture { name, ty } => {
                w.push(1);
                name.put(w);
                ty.put(w)
            }
        }
    }
    fn get(r: &mut Reader) -> Option<Self> {
        Some(match tag(r)? {
            0 => RoutePart::Text(Store::get(r)?),
            1 => RoutePart::Capture { name: Store::get(r)?, ty: Store::get(r)? },
            _ => return None,
        })
    }
}

impl Store for Pattern {
    fn put(&self, w: &mut Vec<u8>) {
        match self {
            Pattern::Wild(s) => {
                w.push(0);
                s.put(w)
            }
            Pattern::Bind(n, s) => {
                w.push(1);
                n.put(w);
                s.put(w)
            }
            Pattern::Lit(e) => {
                w.push(2);
                e.put(w)
            }
            Pattern::Variant { path, args, span } => {
                w.push(3);
                path.put(w);
                args.put(w);
                span.put(w)
            }
            Pattern::Tuple(ps, s) => {
                w.push(4);
                ps.put(w);
                s.put(w)
            }
            Pattern::Route(ps, s) => {
                w.push(5);
                ps.put(w);
                s.put(w)
            }
            Pattern::Or(ps, s) => {
                w.push(6);
                ps.put(w);
                s.put(w)
            }
            Pattern::Range { lo, hi, span } => {
                w.push(7);
                lo.put(w);
                hi.put(w);
                span.put(w)
            }
            Pattern::As(p, n, s) => {
                w.push(8);
                p.put(w);
                n.put(w);
                s.put(w)
            }
            Pattern::Record { path, fields, rest, span } => {
                w.push(9);
                path.put(w);
                fields.put(w);
                rest.put(w);
                span.put(w)
            }
            Pattern::Array { elems, rest, span } => {
                w.push(10);
                elems.put(w);
                rest.put(w);
                span.put(w)
            }
        }
    }
    fn get(r: &mut Reader) -> Option<Self> {
        Some(match tag(r)? {
            0 => Pattern::Wild(Store::get(r)?),
            1 => Pattern::Bind(Store::get(r)?, Store::get(r)?),
            2 => Pattern::Lit(Store::get(r)?),
            3 => Pattern::Variant { path: Store::get(r)?, args: Store::get(r)?, span: Store::get(r)? },
            4 => Pattern::Tuple(Store::get(r)?, Store::get(r)?),
            5 => Pattern::Route(Store::get(r)?, Store::get(r)?),
            6 => Pattern::Or(Store::get(r)?, Store::get(r)?),
            7 => Pattern::Range { lo: Store::get(r)?, hi: Store::get(r)?, span: Store::get(r)? },
            8 => Pattern::As(Store::get(r)?, Store::get(r)?, Store::get(r)?),
            9 => Pattern::Record { path: Store::get(r)?, fields: Store::get(r)?, rest: Store::get(r)?, span: Store::get(r)? },
            10 => Pattern::Array { elems: Store::get(r)?, rest: Store::get(r)?, span: Store::get(r)? },
            _ => return None,
        })
    }
}

impl Store for Dim {
    fn put(&self, w: &mut Vec<u8>) {
        match self {
            Dim::Size(n) => {
                w.push(0);
                n.put(w)
            }
            Dim::Any => w.push(1),
            Dim::Name(n) => {
                w.push(2);
                n.put(w)
            }
        }
    }
    fn get(r: &mut Reader) -> Option<Self> {
        Some(match tag(r)? {
            0 => Dim::Size(Store::get(r)?),
            1 => Dim::Any,
            2 => Dim::Name(Store::get(r)?),
            _ => return None,
        })
    }
}

impl Store for Type {
    fn put(&self, w: &mut Vec<u8>) {
        match self {
            Type::Named(n, s) => {
                w.push(0);
                n.put(w);
                s.put(w)
            }
            Type::App(n, args, s) => {
                w.push(1);
                n.put(w);
                args.put(w);
                s.put(w)
            }
            Type::Array(t, s) => {
                w.push(2);
                t.put(w);
                s.put(w)
            }
            Type::Sized(t, n, s) => {
                w.push(3);
                t.put(w);
                n.put(w);
                s.put(w)
            }
            Type::Shaped(t, dims, s) => {
                w.push(4);
                t.put(w);
                dims.put(w);
                s.put(w)
            }
            Type::Map(k, v, s) => {
                w.push(5);
                k.put(w);
                v.put(w);
                s.put(w)
            }
            Type::Tuple(ts, s) => {
                w.push(6);
                ts.put(w);
                s.put(w)
            }
            Type::Ptr(t, s) => {
                w.push(7);
                t.put(w);
                s.put(w)
            }
            Type::Fn(ps, ret, s) => {
                w.push(8);
                ps.put(w);
                ret.put(w);
                s.put(w)
            }
        }
    }
    fn get(r: &mut Reader) -> Option<Self> {
        Some(match tag(r)? {
            0 => Type::Named(Store::get(r)?, Store::get(r)?),
            1 => Type::App(Store::get(r)?, Store::get(r)?, Store::get(r)?),
            2 => Type::Array(Store::get(r)?, Store::get(r)?),
            3 => Type::Sized(Store::get(r)?, Store::get(r)?, Store::get(r)?),
            4 => Type::Shaped(Store::get(r)?, Store::get(r)?, Store::get(r)?),
            5 => Type::Map(Store::get(r)?, Store::get(r)?, Store::get(r)?),
            6 => Type::Tuple(Store::get(r)?, Store::get(r)?),
            7 => Type::Ptr(Store::get(r)?, Store::get(r)?),
            8 => Type::Fn(Store::get(r)?, Store::get(r)?, Store::get(r)?),
            _ => return None,
        })
    }
}

impl Store for Effect {
    fn put(&self, w: &mut Vec<u8>) {
        w.push(match self {
            Effect::Pure => 0,
            Effect::Concurrent => 1,
            Effect::Ordered => 2,
            Effect::Sync => 3,
        })
    }
    fn get(r: &mut Reader) -> Option<Self> {
        Some(match tag(r)? {
            0 => Effect::Pure,
            1 => Effect::Concurrent,
            2 => Effect::Ordered,
            3 => Effect::Sync,
            _ => return None,
        })
    }
}

impl Store for Stmt {
    fn put(&self, w: &mut Vec<u8>) {
        match self {
            Stmt::Let { name, mutable, ty, value, span } => {
                w.push(0);
                name.put(w);
                mutable.put(w);
                ty.put(w);
                value.put(w);
                span.put(w)
            }
            Stmt::Assign { name, index, value, span } => {
                w.push(1);
                name.put(w);
                index.put(w);
                value.put(w);
                span.put(w)
            }
            Stmt::Expr(e) => {
                w.push(2);
                e.put(w)
            }
            Stmt::Return(e, s) => {
                w.push(3);
                e.put(w);
                s.put(w)
            }
            Stmt::LetTuple { names, value, span } => {
                w.push(4);
                names.put(w);
                value.put(w);
                span.put(w)
            }
            Stmt::LetElse { name, ty, value, els, span } => {
                w.push(5);
                name.put(w);
                ty.put(w);
                value.put(w);
                els.put(w);
                span.put(w)
            }
            Stmt::While { cond, body, span } => {
                w.push(6);
                cond.put(w);
                body.put(w);
                span.put(w)
            }
            Stmt::Break(s) => {
                w.push(7);
                s.put(w)
            }
        }
    }
    fn get(r: &mut Reader) -> Option<Self> {
        Some(match tag(r)? {
            0 => Stmt::Let { name: Store::get(r)?, mutable: Store::get(r)?, ty: Store::get(r)?, value: Store::get(r)?, span: Store::get(r)? },
            1 => Stmt::Assign { name: Store::get(r)?, index: Store::get(r)?, value: Store::get(r)?, span: Store::get(r)? },
            2 => Stmt::Expr(Store::get(r)?),
            3 => Stmt::Return(Store::get(r)?, Store::get(r)?),
            4 => Stmt::LetTuple { names: Store::get(r)?, value: Store::get(r)?, span: Store::get(r)? },
            5 => Stmt::LetElse { name: Store::get(r)?, ty: Store::get(r)?, value: Store::get(r)?, els: Store::get(r)?, span: Store::get(r)? },
            6 => Stmt::While { cond: Store::get(r)?, body: Store::get(r)?, span: Store::get(r)? },
            7 => Stmt::Break(Store::get(r)?),
            _ => return None,
        })
    }
}

const BIN_OPS: [BinOp; 22] = {
    use BinOp::*;
    [Add, Sub, Mul, Div, Mod, Eq, Ne, Lt, Le, Gt, Ge, And, Or, IntDiv, Max, Min, BitAnd, BitOr, BitXor, Shl, Shr, UShr]
};

const UN_OPS: [UnOp; 4] = [UnOp::Neg, UnOp::Not, UnOp::Abs, UnOp::BitNot];

impl Store for BinOp {
    fn put(&self, w: &mut Vec<u8>) {
        w.push(*self as u8)
    }
    fn get(r: &mut Reader) -> Option<Self> {
        BIN_OPS.get(r.byte()? as usize).copied()
    }
}

impl Store for UnOp {
    fn put(&self, w: &mut Vec<u8>) {
        w.push(*self as u8)
    }
    fn get(r: &mut Reader) -> Option<Self> {
        UN_OPS.get(r.byte()? as usize).copied()
    }
}

impl Store for Prim {
    fn put(&self, w: &mut Vec<u8>) {
        w.push(*self as u8)
    }
    fn get(r: &mut Reader) -> Option<Self> {
        let b = r.byte()?;
        PRIMS.iter().find(|p| p.prim as u8 == b).map(|p| p.prim)
    }
}

impl Store for ExprKind {
    fn put(&self, w: &mut Vec<u8>) {
        match self {
            ExprKind::Int(v) => {
                w.push(0);
                v.put(w)
            }
            ExprKind::Float(v) => {
                w.push(1);
                v.put(w)
            }
            ExprKind::Str(v) => {
                w.push(2);
                v.put(w)
            }
            ExprKind::Bool(v) => {
                w.push(3);
                v.put(w)
            }
            ExprKind::Array(xs) => {
                w.push(4);
                xs.put(w)
            }
            ExprKind::Path(p) => {
                w.push(5);
                p.put(w)
            }
            ExprKind::Call { callee, args } => {
                w.push(6);
                callee.put(w);
                args.put(w)
            }
            ExprKind::TypeArg(t) => {
                w.push(7);
                t.put(w)
            }
            ExprKind::Index { base, index } => {
                w.push(8);
                base.put(w);
                index.put(w)
            }
            ExprKind::Unary { op, expr } => {
                w.push(9);
                op.put(w);
                expr.put(w)
            }
            ExprKind::Binary { op, lhs, rhs } => {
                w.push(10);
                op.put(w);
                lhs.put(w);
                rhs.put(w)
            }
            ExprKind::Prim { prim, args } => {
                w.push(11);
                prim.put(w);
                args.put(w)
            }
            ExprKind::Lambda { params, body } => {
                w.push(12);
                params.put(w);
                body.put(w)
            }
            ExprKind::OpRef(op) => {
                w.push(13);
                op.put(w)
            }
            ExprKind::Map(kvs) => {
                w.push(14);
                kvs.put(w)
            }
            ExprKind::Arms { params, body } => {
                w.push(15);
                params.put(w);
                body.put(w)
            }
            ExprKind::Field { base, name } => {
                w.push(16);
                base.put(w);
                name.put(w)
            }
            ExprKind::Record { path, fields } => {
                w.push(17);
                path.put(w);
                fields.put(w)
            }
            ExprKind::With { base, fields } => {
                w.push(18);
                base.put(w);
                fields.put(w)
            }
            ExprKind::Match { scrut, arms } => {
                w.push(19);
                scrut.put(w);
                arms.put(w)
            }
            ExprKind::Interp(parts) => {
                w.push(20);
                parts.put(w)
            }
            ExprKind::Tuple(xs) => {
                w.push(21);
                xs.put(w)
            }
            ExprKind::Named { name, value } => {
                w.push(22);
                name.put(w);
                value.put(w)
            }
            ExprKind::If { cond, then, els } => {
                w.push(23);
                cond.put(w);
                then.put(w);
                els.put(w)
            }
            ExprKind::Block(b) => {
                w.push(24);
                b.put(w)
            }
            ExprKind::Unsafe(b) => {
                w.push(25);
                b.put(w)
            }
        }
    }
    fn get(r: &mut Reader) -> Option<Self> {
        let g = Store::get;
        Some(match tag(r)? {
            0 => ExprKind::Int(Store::get(r)?),
            1 => ExprKind::Float(Store::get(r)?),
            2 => ExprKind::Str(Store::get(r)?),
            3 => ExprKind::Bool(Store::get(r)?),
            4 => ExprKind::Array(Store::get(r)?),
            5 => ExprKind::Path(Store::get(r)?),
            6 => ExprKind::Call { callee: g(r)?, args: Store::get(r)? },
            7 => ExprKind::TypeArg(Store::get(r)?),
            8 => ExprKind::Index { base: g(r)?, index: g(r)? },
            9 => ExprKind::Unary { op: Store::get(r)?, expr: g(r)? },
            10 => ExprKind::Binary { op: Store::get(r)?, lhs: g(r)?, rhs: g(r)? },
            11 => ExprKind::Prim { prim: Store::get(r)?, args: Store::get(r)? },
            12 => ExprKind::Lambda { params: Store::get(r)?, body: g(r)? },
            13 => ExprKind::OpRef(Store::get(r)?),
            14 => ExprKind::Map(Store::get(r)?),
            15 => ExprKind::Arms { params: Store::get(r)?, body: Store::get(r)? },
            16 => ExprKind::Field { base: g(r)?, name: Store::get(r)? },
            17 => ExprKind::Record { path: Store::get(r)?, fields: Store::get(r)? },
            18 => ExprKind::With { base: g(r)?, fields: Store::get(r)? },
            19 => ExprKind::Match { scrut: g(r)?, arms: Store::get(r)? },
            20 => ExprKind::Interp(Store::get(r)?),
            21 => ExprKind::Tuple(Store::get(r)?),
            22 => ExprKind::Named { name: Store::get(r)?, value: g(r)? },
            23 => ExprKind::If { cond: g(r)?, then: Store::get(r)?, els: Store::get(r)? },
            24 => ExprKind::Block(Store::get(r)?),
            25 => ExprKind::Unsafe(Store::get(r)?),
            _ => return None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_reads_back_as_written() {
        let src = "module main\n\ntype Shape = Circle(f64) | Rect(f64, f64)\n\npub fn area(s: Shape) -> f64 {\n    match s {\n        Circle(r) => 3.14 * r * r,\n        Rect(w, h) => w * h,\n    }\n}\n\nfn main() {\n    let xs = [1, 2, 3]\n    let m = [\"a\": 1]\n    for x in xs { print(\"{x} {-x}\") }\n    print(+/ (xs ¨ (x => x * 2)))\n    print(area(Rect(2.0, 3.0)))\n}\n";
        let ast = crate::parser::parse_file(src).unwrap();
        let bytes = encode(&ast);
        let back = decode(&bytes).expect("decodes");
        assert_eq!(format!("{ast:?}"), format!("{back:?}"));
        // cut short, or with a byte too many: not a file
        assert!(decode(&bytes[..bytes.len() - 1]).is_none());
        let mut more = bytes.clone();
        more.push(0);
        assert!(decode(&more).is_none());
    }
}

//! Appending in place of a list in between: `concat(acc, ys)` where `ys` is
//! a counted loop that only appends to a list it starts empty (a
//! `flatten(⍳ m ¨ …)` lowered as a loop, perhaps a helper's body lowered in
//! place) becomes that loop appending onto `acc` itself: the pieces go
//! straight into `acc`, and `ys` is never made. `rle`'s encoder: each run's
//! pairs (a helper's own flatten) appended to the encoded list, where a list
//! was made, appended and freed per run.
//!
//! Appending is all the loop does with its list (it never measures or reads
//! it), so starting it from `acc`'s elements instead of none appends the
//! same numbers after them: `concat(acc, ys)` exactly. Ownership is decided
//! afterwards as anywhere ([`crate::own`]): `acc` handed over at its last use
//! (changed in place), else the loop's own copy.

use crate::{Function, Op, Region, Val};

/// Rewrites every such `concat` of the function.
pub fn function(f: &mut Function) {
    let mut uses = vec![0u32; f.values as usize];
    count(&f.body, &mut uses);
    region(&mut f.body, &uses);
}

fn region(r: &mut Region, uses: &[u32]) {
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
    let mut k = 0;
    while k < r.insts.len() {
        if append_one(r, k, uses) {
            // (the concat and the empty list before it are gone: what
            // followed the concat is now at k - 1)
            k -= 1;
        } else {
            k += 1;
        }
    }
}

/// `r.insts[k]` rewritten when it is such a `concat` (it is then gone, and
/// the loop gives its value); whether it was.
fn append_one(r: &mut Region, k: usize, uses: &[u32]) -> bool {
    let Op::Concat { list: acc, value: ys, .. } = r.insts[k].op else { return false };
    let n = |v: Val| uses.get(v.0 as usize).copied().unwrap_or(0);
    if n(ys) != 1 || acc == ys {
        return false;
    }
    let Some(j) = r.insts[..k].iter().position(|i| i.dst == ys) else { return false };
    let Op::Loop { init, var, count: Some(_), done: None, step, extra, .. } = &r.insts[j].op else { return false };
    if !extra.is_empty() || !appends_only(step, *var) || step.mentions(acc) {
        return false;
    }
    // the loop's first list: an empty one made for it alone
    let init = *init;
    let Some(z) = r.insts[..j].iter().position(|i| i.dst == init) else { return false };
    if !matches!(&r.insts[z].op, Op::Join(ps) if ps.is_empty()) || n(init) != 1 {
        return false;
    }
    // `acc` there already where the loop is (defined before it, or
    // outside this region)
    if r.insts[j..k].iter().any(|i| i.dst == acc) {
        return false;
    }
    let dst = r.insts[k].dst;
    if let Op::Loop { init, .. } = &mut r.insts[j].op {
        *init = acc;
    }
    r.insts[j].dst = dst;
    r.insts.remove(k);
    r.insts.remove(z);
    true
}

/// Whether `step` (of a loop over the list `var`) only appends to it: a
/// chain of `concat`s and `push`es onto it, each onto the last, of values
/// not made from it, the last the list it yields; nothing else reads it.
fn appends_only(step: &Region, var: Val) -> bool {
    let mut cur = var;
    for i in &step.insts {
        match &i.op {
            Op::Concat { list, value, .. } | Op::Push { list, value, .. } if *list == cur && *value != cur => cur = i.dst,
            op => {
                if op.operands().contains(&cur) || op.regions().iter().any(|g| g.mentions(cur)) {
                    return false;
                }
            }
        }
    }
    cur != var && step.result == Some(cur)
}

/// How many times each value is read (a region's result counts as a read).
fn count(r: &Region, uses: &mut [u32]) {
    for i in &r.insts {
        for a in i.op.operands() {
            if let Some(n) = uses.get_mut(a.0 as usize) {
                *n += 1;
            }
        }
        for g in i.op.regions() {
            count(g, uses);
        }
    }
    if let Some(v) = r.result
        && let Some(n) = uses.get_mut(v.0 as usize)
    {
        *n += 1;
    }
}

#[cfg(test)]
mod tests {
    use crate::{Function, Inst, Op, Region, Ty, Val};

    fn inst(dst: u32, ty: Ty, op: Op) -> Inst {
        Inst { dst: Val(dst), ty, op, span: mimic_syntax::Span::default() }
    }

    fn list() -> Ty {
        Ty::List(mimic_check::types::Ty::Arr(mimic_check::types::El::I64, 0))
    }

    /// `%2 = concat %0, loop(join [], push)`: the loop appends onto %0.
    fn func(step_reads_len: bool) -> Function {
        let mut step = Region::default();
        let mut last = Val(4);
        if step_reads_len {
            step.insts.push(inst(7, Ty::I64, Op::Len(Val(4))));
        }
        step.insts.push(inst(6, list(), Op::Push { list: last, value: Val(5), moved: false }));
        last = Val(6);
        step.result = Some(last);
        let body = Region {
            insts: vec![
                inst(0, list(), Op::Param(0)),
                inst(1, Ty::I64, Op::Param(1)),
                inst(3, list(), Op::Join(Vec::new())),
                inst(2, list(), Op::Loop { init: Val(3), var: Val(4), count: Some(Val(1)), index: Some(Val(5)), done: None, step, moved: false, extra: Vec::new() }),
                inst(8, list(), Op::Concat { list: Val(0), value: Val(2), moved: false }),
            ],
            result: Some(Val(8)),
        };
        Function { name: "f".into(), params: vec![("a".into(), list()), ("n".into(), Ty::I64)], ret: list(), body, values: 9, inlined: Vec::new(), stack: Vec::new(), ret_block: None }
    }

    #[test]
    fn a_loop_appending_to_nothing_appends_onto_the_list() {
        let mut f = func(false);
        super::function(&mut f);
        assert_eq!(f.body.insts.len(), 3);
        let Op::Loop { init, .. } = &f.body.insts[2].op else { panic!() };
        assert_eq!(*init, Val(0));
        assert_eq!(f.body.insts[2].dst, Val(8));
    }

    #[test]
    fn a_loop_measuring_its_list_is_kept() {
        let mut f = func(true);
        super::function(&mut f);
        assert_eq!(f.body.insts.len(), 5);
    }
}

//! A list in registers read and written at indices known only when running
//! (an interpreter's tape or operand stack, `put(m.tape, m.ptr, …)`), kept
//! in one stack slot, as C keeps its array.
//!
//! A list of a known length lives in registers (`[16 x i64]`): a read at a
//! running index chose its element with a compare and a select for each
//! one, or stored the whole list to read one; a write made every element
//! again, a compare and a select each. In `brainf`'s loop over its tape of
//! 16 cells, and `vm`'s over its stack of 16 numbers, that was most of the
//! work, and on x86 the 16 numbers were more than its registers hold.
//!
//! Such a read or write is made a call of its own (`mim.list.get…`,
//! `mim.list.put…`), which LLVM's passes keep as they are, and after them
//! the lists it reads and writes, with every list they come from or go on
//! to (through phis, `put`s and element writes: the web of one list), are
//! given one stack slot when no two of them are needed at once (each
//! written only when what it was made from is not read again). Then a
//! write stores one number, a read loads one, and the loop carries no list
//! in registers. Where they cannot, each call is made what it was before:
//! the selects (a list known when compiling, a table, read from a constant
//! of the program). On one core (Apple M3 Pro) `vm` ran 694 million
//! instructions, now 335 (0.14 s to 0.08 s), `brainf` 606, now 300 (0.15 s
//! to 0.10 s), `roman` 1,881, now 1,728; the rest of the corpus that
//! makes such reads (`filters`, `sha256`, `sudoku`, `xmltags`,
//! `chacha20`) the same.
//!
//! A loop's state record can carry such a list in one of its fields
//! (`vm`'s `stack` in `{ pc, sp, steps, stack, regs }`, the record handed
//! whole to `binary(v, op)`, which LLVM inlines). Each field of a record
//! holding a list of the web is then a value of the web too: read out
//! (`extractvalue`), written (`insertvalue`), passed on while other
//! fields change, and joined by phis, it is the list in the slot. Values
//! that are one list (a field and the list written into it, two phis whose
//! incoming values are one list on every edge) may be live at once; a
//! record's field written over before it is read again is no value of the
//! web. Before, the record took the whole list from the slot at each step
//! and stored it back after each `binary`: 16 loads and 16 stores a step,
//! placed by LLVM where its other choices put them (`vm` 287 M
//! instructions with the typed reads' kind check, 418 M without it); now
//! 206 M either way. A record given whole to something else (a call, a
//! store) gets its field filled from the slot just before.

use super::*;
use inkwell::llvm_sys::core as llc;
use inkwell::llvm_sys::prelude::{LLVMTypeRef, LLVMValueRef};
use inkwell::types::ArrayType;
use inkwell::values::{AsValueRef, FunctionValue, InstructionOpcode, InstructionValue};
use std::collections::{HashMap, HashSet};

const GET: &str = "mim.list.get.";

/// Whether one block may hand a web's phis the same constant list on more
/// than one edge (`MIMIC_TAPE_EDGES=0`: not, as before, to compare).
fn same_const_edges() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("MIMIC_TAPE_EDGES").as_deref() != Ok("0"))
}
const PUT: &str = "mim.list.put.";

type K = usize;

fn key(v: LLVMValueRef) -> K {
    v as usize
}

fn insts(b: BasicBlock<'_>) -> Vec<InstructionValue<'_>> {
    let mut out = vec![];
    let mut i = b.get_first_instruction();
    while let Some(x) = i {
        out.push(x);
        i = x.get_next_instruction();
    }
    out
}

fn succs(t: InstructionValue<'_>) -> Vec<BasicBlock<'_>> {
    // SAFETY: a terminator of this module
    let n = unsafe { llc::LLVMGetNumSuccessors(t.as_value_ref()) };
    (0..n).filter_map(|k| unsafe { BasicBlock::new(llc::LLVMGetSuccessor(t.as_value_ref(), k)) }).collect()
}

/// Which marker `i` calls, if one: (a write, its list's type).
fn marker(i: InstructionValue<'_>) -> Option<bool> {
    if i.get_opcode() != InstructionOpcode::Call {
        return None;
    }
    let c = inkwell::values::CallSiteValue::try_from(i).ok()?;
    let f = c.get_called_fn_value()?;
    let name = f.get_name().to_bytes();
    if name.starts_with(GET.as_bytes()) {
        Some(false)
    } else if name.starts_with(PUT.as_bytes()) {
        Some(true)
    } else {
        None
    }
}

fn operand(i: InstructionValue<'_>, k: u32) -> LLVMValueRef {
    // SAFETY: an instruction of this module, k below its operand count
    unsafe { llc::LLVMGetOperand(i.as_value_ref(), k) }
}

fn is_local(v: LLVMValueRef) -> bool {
    // SAFETY: a value of this module
    unsafe { !llc::LLVMIsAInstruction(v).is_null() || !llc::LLVMIsAArgument(v).is_null() }
}

fn type_of(v: LLVMValueRef) -> LLVMTypeRef {
    // SAFETY: a value of this module
    unsafe { llc::LLVMTypeOf(v) }
}

/// The key of field `k` of a record value `v` (a struct): the list a loop's
/// state record carries there, as a value of its own in a web (pointers
/// stay below 2^56).
fn pk(v: LLVMValueRef, k: u32) -> K {
    key(v) | ((k as usize + 1) << 56)
}

/// Whether `t` is a struct type, and its number of fields.
fn fields(t: LLVMTypeRef) -> u32 {
    // SAFETY: a type of this module
    unsafe {
        if llc::LLVMGetTypeKind(t) == inkwell::llvm_sys::LLVMTypeKind::LLVMStructTypeKind {
            llc::LLVMCountStructElementTypes(t)
        } else {
            0
        }
    }
}

/// The type of field `k` of the struct type `t`.
fn field_type(t: LLVMTypeRef, k: u32) -> LLVMTypeRef {
    // SAFETY: a struct type of this module, k below its field count
    unsafe { llc::LLVMStructGetTypeAtIndex(t, k) }
}

/// The one index of an `insertvalue` or `extractvalue` with one.
fn one_index(i: InstructionValue<'_>) -> Option<u32> {
    if !matches!(i.get_opcode(), InstructionOpcode::InsertValue | InstructionOpcode::ExtractValue) {
        return None;
    }
    // SAFETY: an insertvalue or extractvalue of this module
    unsafe { (llc::LLVMGetNumIndices(i.as_value_ref()) == 1).then(|| *llc::LLVMGetIndices(i.as_value_ref())) }
}

/// The web's values `i` reads (by their numbers in `num`): its operands
/// that are lists of the web, and the fields of records it reads that
/// carry one. Not a record's field it writes over (`insertvalue r, x, k`
/// reads every field of `r` but `k`), nor one it does not read
/// (`extractvalue r, j`, another field).
fn web_uses(i: InstructionValue<'_>, num: &HashMap<K, usize>) -> Vec<(u32, usize, Option<u32>)> {
    let mut out = Vec::new();
    let idx = one_index(i);
    for oi in 0..i.get_num_operands() {
        let o = operand(i, oi);
        if let Some(&u) = num.get(&key(o)) {
            out.push((oi, u, None));
        }
        if !is_local(o) {
            continue;
        }
        for k in 0..fields(type_of(o)) {
            let Some(&u) = num.get(&pk(o, k)) else { continue };
            match i.get_opcode() {
                InstructionOpcode::InsertValue if oi == 0 && idx == Some(k) => {}
                // (passed on to a record whose field is never read, or
                // read out as a list never read: no use)
                InstructionOpcode::InsertValue if oi == 0 && !num.contains_key(&pk(i.as_value_ref(), k)) => {}
                InstructionOpcode::ExtractValue if idx.is_some() && idx != Some(k) => {}
                InstructionOpcode::ExtractValue if idx == Some(k) && !num.contains_key(&key(i.as_value_ref())) => {}
                _ => out.push((oi, u, Some(k))),
            }
        }
    }
    out
}

/// The web's values `i` defines: itself, a list; or, a record, the fields
/// that carry one.
fn web_defs(i: InstructionValue<'_>, num: &HashMap<K, usize>) -> Vec<usize> {
    let v = i.as_value_ref();
    let mut out: Vec<usize> = num.get(&key(v)).copied().into_iter().collect();
    for k in 0..fields(type_of(v)) {
        if let Some(&m) = num.get(&pk(v, k)) {
            out.push(m);
        }
    }
    out
}

/// Whether the field `ins` (an `insertvalue` into a record) sets is never
/// read: the record goes on only through phis and other fields' writes,
/// and is read only at other fields (as a loop's state record, its list
/// carried apart).
fn field_dead(ins: LLVMValueRef) -> bool {
    // SAFETY: an insertvalue of this module
    let (n, k) = unsafe { (llc::LLVMGetNumIndices(ins), *llc::LLVMGetIndices(ins)) };
    // SAFETY: a value of this module
    if n != 1 || unsafe { llc::LLVMGetTypeKind(type_of(ins)) } != inkwell::llvm_sys::LLVMTypeKind::LLVMStructTypeKind {
        return false;
    }
    let mut seen: HashSet<K> = HashSet::new();
    let mut todo = vec![ins];
    while let Some(v) = todo.pop() {
        if !seen.insert(key(v)) {
            continue;
        }
        // SAFETY: walking the uses of a value of this module
        unsafe {
            let mut u = llc::LLVMGetFirstUse(v);
            while !u.is_null() {
                let user = llc::LLVMGetUser(u);
                u = llc::LLVMGetNextUse(u);
                if llc::LLVMIsAInstruction(user).is_null() {
                    return false;
                }
                match llc::LLVMGetInstructionOpcode(user) {
                    inkwell::llvm_sys::LLVMOpcode::LLVMPHI => todo.push(user),
                    inkwell::llvm_sys::LLVMOpcode::LLVMInsertValue if llc::LLVMGetOperand(user, 0) == v && llc::LLVMGetNumIndices(user) >= 1 => {
                        // (this field written again: what it held is gone)
                        if *llc::LLVMGetIndices(user) != k || llc::LLVMGetNumIndices(user) > 1 {
                            todo.push(user);
                        }
                    }
                    inkwell::llvm_sys::LLVMOpcode::LLVMExtractValue if llc::LLVMGetNumIndices(user) >= 1 && *llc::LLVMGetIndices(user) != k => {}
                    _ => return false,
                }
            }
        }
    }
    true
}

/// A small set of the web's values, by their number.
#[derive(Clone, PartialEq)]
struct Set(Vec<u64>);

impl Set {
    fn new(n: usize) -> Set {
        Set(vec![0; n.div_ceil(64)])
    }
    fn has(&self, k: usize) -> bool {
        self.0[k / 64] >> (k % 64) & 1 == 1
    }
    fn add(&mut self, k: usize) {
        self.0[k / 64] |= 1 << (k % 64);
    }
    fn del(&mut self, k: usize) {
        self.0[k / 64] &= !(1 << (k % 64));
    }
    fn union(&mut self, o: &Set) {
        for (a, b) in self.0.iter_mut().zip(&o.0) {
            *a |= *b;
        }
    }
    fn empty(&self) -> bool {
        self.0.iter().all(|w| *w == 0)
    }
}

impl<'ctx> Cg<'ctx, '_> {
    /// Whether reads and writes at running indices become markers (see the
    /// module's comment): optimised builds for a CPU.
    pub(crate) fn tapes_on(&self) -> bool {
        if self.opt_level == 0 {
            return false;
        }
        let t = self.module.get_triple().as_str().to_string_lossy().into_owned();
        !(t.starts_with("nvptx") || t.starts_with("amdgcn") || t.starts_with("spirv") || t.starts_with("bpf"))
    }

    fn tape_fn(&self, put: bool, t: ArrayType<'ctx>) -> FunctionValue<'ctx> {
        let el = t.get_element_type();
        let elname = if el.is_float_type() { "f64".to_string() } else { format!("i{}", el.into_int_type().get_bit_width()) };
        let name = format!("{}{}x{}", if put { PUT } else { GET }, t.len(), elname);
        if let Some(f) = self.module.get_function(&name) {
            return f;
        }
        let i64t = self.ctx.i64_type();
        let ft = if put { t.fn_type(&[t.into(), i64t.into(), el.into()], false) } else { el.fn_type(&[t.into(), i64t.into()], false) };
        let f = self.module.add_function(&name, ft, Some(inkwell::module::Linkage::External));
        let none = self.ctx.create_enum_attribute(inkwell::attributes::Attribute::get_named_enum_kind_id("memory"), 0);
        f.add_attribute(inkwell::attributes::AttributeLoc::Function, none);
        for n in ["nounwind", "willreturn", "nosync", "nofree"] {
            f.add_attribute(inkwell::attributes::AttributeLoc::Function, self.ctx.create_enum_attribute(inkwell::attributes::Attribute::get_named_enum_kind_id(n), 0));
        }
        f
    }

    /// Element `i` (in bounds) of `arr`, as a marker.
    pub(crate) fn tape_get(&self, arr: inkwell::values::ArrayValue<'ctx>, i: IntValue<'ctx>) -> R<BasicValueEnum<'ctx>> {
        let f = self.tape_fn(false, arr.get_type());
        self.b.build_call(f, &[arr.into(), i.into()], "").s()?.try_as_basic_value().basic().ok_or_else(|| "internal compiler error: a list read".into())
    }

    /// `arr` with element `i` (in bounds) `x`, as a marker.
    pub(crate) fn tape_put(&self, arr: inkwell::values::ArrayValue<'ctx>, i: IntValue<'ctx>, x: BasicValueEnum<'ctx>) -> R<inkwell::values::ArrayValue<'ctx>> {
        let f = self.tape_fn(true, arr.get_type());
        Ok(self.b.build_call(f, &[arr.into(), i.into(), x.into()], "").s()?.try_as_basic_value().basic().ok_or("internal compiler error: a list write")?.into_array_value())
    }

    /// After LLVM's passes: each function's markers, their lists in a stack
    /// slot where they can be (`demote`), the rest as selects; the
    /// functions changed tidied by `tidy`.
    pub(crate) fn lower_tapes(&self, demote: bool, tidy: &str, tm: &TargetMachine) -> R<()> {
        let fns: Vec<FunctionValue<'ctx>> = self.module.get_functions().filter(|f| f.count_basic_blocks() > 0).collect();
        let mut any = false;
        for f in fns {
            let has = f.get_basic_blocks().into_iter().any(|b| insts(b).into_iter().any(|i| marker(i).is_some()));
            if !has {
                continue;
            }
            any = true;
            if demote {
                while self.demote(f)? {}
            }
            self.expand(f)?;
            if !tidy.is_empty() {
                self.run_on(f, tidy, tm)?;
            }
        }
        if any {
            let marks: Vec<FunctionValue<'ctx>> = self.module.get_functions().filter(|f| {
                let n = f.get_name().to_bytes();
                n.starts_with(GET.as_bytes()) || n.starts_with(PUT.as_bytes())
            }).collect();
            for f in marks {
                // SAFETY: no calls of it are left
                unsafe { f.delete() };
            }
        }
        Ok(())
    }

    /// One web of lists of `f` reached by a marker given one stack slot;
    /// whether one was.
    fn demote(&self, f: FunctionValue<'ctx>) -> R<bool> {
        let blocks = f.get_basic_blocks();
        let all: Vec<(usize, InstructionValue<'ctx>)> = blocks.iter().enumerate().flat_map(|(b, bb)| insts(*bb).into_iter().map(move |i| (b, i))).collect();
        // the types of lists the markers handle
        let mut types: HashSet<usize> = HashSet::new();
        for (_, i) in &all {
            if marker(*i).is_some() {
                types.insert(type_of(operand(*i, 0)) as usize);
            }
        }
        let listy = |v: LLVMValueRef| types.contains(&(type_of(v) as usize));
        // the webs: values of those types joined through phis, writes and
        // selects (union-find over value keys)
        let mut parent: HashMap<K, K> = HashMap::new();
        fn find(p: &mut HashMap<K, K>, k: K) -> K {
            let mut r = k;
            while let Some(&q) = p.get(&r) {
                if q == r {
                    break;
                }
                r = q;
            }
            let mut x = k;
            while x != r {
                let n = p[&x];
                p.insert(x, r);
                x = n;
            }
            r
        }
        let join = |p: &mut HashMap<K, K>, a: K, b: K| {
            p.entry(a).or_insert(a);
            p.entry(b).or_insert(b);
            let (ra, rb) = (find(p, a), find(p, b));
            if ra != rb {
                p.insert(ra, rb);
            }
        };
        let mut bad_sel: Vec<K> = Vec::new();
        // a record's fields that hold such a list (a loop's state record
        // and its tape): each a value of the web, carried by the record
        let carried = |t: LLVMTypeRef| -> Vec<u32> { (0..fields(t)).filter(|k| types.contains(&(field_type(t, *k) as usize))).collect() };
        for p in f.get_param_iter() {
            let pv = p.as_value_ref();
            if listy(pv) {
                parent.entry(key(pv)).or_insert(key(pv));
            }
            for k in carried(type_of(pv)) {
                parent.entry(pk(pv, k)).or_insert(pk(pv, k));
            }
        }
        for (_, i) in &all {
            let v = i.as_value_ref();
            let held = carried(type_of(v));
            if !held.is_empty() {
                for &k in &held {
                    parent.entry(pk(v, k)).or_insert(pk(v, k));
                }
                match i.get_opcode() {
                    // a record from others: each field from theirs
                    InstructionOpcode::Phi => {
                        for j in 0..i.get_num_operands() {
                            let o = operand(*i, j);
                            if is_local(o) {
                                for &k in &held {
                                    join(&mut parent, pk(v, k), pk(o, k));
                                }
                            }
                        }
                    }
                    // a field written: that one is the list written, the
                    // others the record's
                    InstructionOpcode::InsertValue if let Some(at) = one_index(*i) => {
                        let (o, x) = (operand(*i, 0), operand(*i, 1));
                        for &k in &held {
                            if k == at {
                                if is_local(x) {
                                    join(&mut parent, pk(v, k), key(x));
                                }
                            } else if is_local(o) {
                                join(&mut parent, pk(v, k), pk(o, k));
                            }
                        }
                    }
                    _ => {}
                }
                continue;
            }
            if !listy(v) {
                continue;
            }
            parent.entry(key(v)).or_insert(key(v));
            // a list read from a record's field: that field's value
            if let Some(k) = one_index(*i)
                && i.get_opcode() == InstructionOpcode::ExtractValue
                && is_local(operand(*i, 0))
                && carried(type_of(operand(*i, 0))).contains(&k)
            {
                join(&mut parent, key(v), pk(operand(*i, 0), k));
                continue;
            }
            match i.get_opcode() {
                InstructionOpcode::Phi => {
                    for k in 0..i.get_num_operands() {
                        let o = operand(*i, k);
                        if is_local(o) {
                            join(&mut parent, key(v), key(o));
                        }
                    }
                }
                InstructionOpcode::InsertValue => {
                    let o = operand(*i, 0);
                    if is_local(o) {
                        join(&mut parent, key(v), key(o));
                    }
                }
                InstructionOpcode::Select => {
                    for k in 1..3 {
                        let o = operand(*i, k);
                        if is_local(o) && listy(o) {
                            join(&mut parent, key(v), key(o));
                        }
                    }
                    bad_sel.push(key(v));
                }
                InstructionOpcode::Call if marker(*i) == Some(true) => {
                    let o = operand(*i, 0);
                    if is_local(o) {
                        join(&mut parent, key(v), key(o));
                    }
                }
                _ => {}
            }
        }
        let bad: HashSet<K> = bad_sel.iter().map(|k| find(&mut parent, *k)).collect();
        let keys: Vec<K> = parent.keys().copied().collect();
        let mut webs: HashMap<K, Vec<K>> = HashMap::new();
        for k in keys {
            let r = find(&mut parent, k);
            webs.entry(r).or_default().push(k);
        }
        // the webs a marker at a running index reaches, one at a time
        let mut roots: Vec<K> = Vec::new();
        for (_, i) in &all {
            let o = operand(*i, 0);
            // SAFETY: a marker's index operand
            let running = || unsafe { llc::LLVMIsAConstantInt(operand(*i, 1)).is_null() };
            if marker(*i).is_some() && is_local(o) && running() {
                let r = find(&mut parent, key(o));
                if !bad.contains(&r) && !roots.contains(&r) {
                    roots.push(r);
                }
            }
        }
        for r in roots {
            if self.demote_web(f, &blocks, &all, &webs[&r])? {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// The web `members` of `f` given one stack slot, when no two of its
    /// values are needed at once; whether it was.
    #[allow(clippy::too_many_lines)]
    fn demote_web(&self, f: FunctionValue<'ctx>, blocks: &[BasicBlock<'ctx>], all: &[(usize, InstructionValue<'ctx>)], members: &[K]) -> R<bool> {
        // only the values whose list is read, then or later: a record's
        // field written over before it is read again (a state record
        // remade each step, its tape carried apart) is no version of the
        // list, and kept would look like a second one live at once
        let members: Vec<K> = {
            let all_num: HashMap<K, usize> = members.iter().enumerate().map(|(j, k)| (*k, j)).collect();
            // each value's sources: the values of the web it is made from
            let mut from: Vec<Vec<usize>> = vec![Vec::new(); members.len()];
            let mut useful = vec![false; members.len()];
            let mut todo = Vec::new();
            for (_, i) in all {
                let defs = web_defs(*i, &all_num);
                if i.get_opcode() == InstructionOpcode::Phi {
                    let v = i.as_value_ref();
                    for k in 0..i.get_num_operands() {
                        let o = operand(*i, k);
                        if let Some(&d) = all_num.get(&key(v))
                            && let Some(&u) = all_num.get(&key(o))
                        {
                            from[d].push(u);
                        }
                        for fk in 0..fields(type_of(v)) {
                            if let (Some(&d), Some(&u)) = (all_num.get(&pk(v, fk)), all_num.get(&pk(o, fk))) {
                                from[d].push(u);
                            }
                        }
                    }
                    continue;
                }
                // a write making a new version, a field passed on or read
                // out: the value made is from the one read; any other use
                // reads it
                let carries = !defs.is_empty() && (marker(*i) == Some(true) || matches!(i.get_opcode(), InstructionOpcode::InsertValue | InstructionOpcode::ExtractValue));
                for (oi, u, _) in web_uses(*i, &all_num) {
                    if carries && (oi == 0 || (i.get_opcode() == InstructionOpcode::InsertValue && oi == 1)) {
                        for &d in &defs {
                            from[d].push(u);
                        }
                    } else if !useful[u] {
                        useful[u] = true;
                        todo.push(u);
                    }
                }
            }
            while let Some(d) = todo.pop() {
                for &u in &from[d] {
                    if !useful[u] {
                        useful[u] = true;
                        todo.push(u);
                    }
                }
            }
            members.iter().enumerate().filter(|(j, _)| useful[*j]).map(|(_, k)| *k).collect()
        };
        let members = &members[..];
        let n = members.len();
        let num: HashMap<K, usize> = members.iter().enumerate().map(|(j, k)| (*k, j)).collect();
        let bidx: HashMap<usize, usize> = blocks.iter().enumerate().map(|(j, b)| (b.as_mut_ptr() as usize, j)).collect();
        let nb = blocks.len();
        // the parameters among them: defined at the top of the entry block
        let params: Vec<usize> = f
            .get_param_iter()
            .flat_map(|p| {
                let pv = p.as_value_ref();
                let mut out: Vec<usize> = num.get(&key(pv)).copied().into_iter().collect();
                out.extend((0..fields(type_of(pv))).filter_map(|k| num.get(&pk(pv, k)).copied()));
                out
            })
            .collect();
        if params.len() > 1 {
            return Ok(false);
        }
        // per block: uses before any def there (upward), defs, phi uses
        // from it (live at its end), the web's phis
        let mut gen_ = vec![Set::new(n); nb];
        let mut kill = vec![Set::new(n); nb];
        let mut out_uses = vec![Set::new(n); nb];
        let mut phis: Vec<Vec<usize>> = vec![Vec::new(); nb];
        // a constant entering a web phi: stored at the end of that block
        // (a record's: the list in its field)
        let mut const_in: Vec<(usize, LLVMValueRef)> = Vec::new();
        // each phi's incoming, by block: a value of the web, or a constant
        let mut phi_in: HashMap<usize, Vec<(usize, Result<usize, K>)>> = HashMap::new();
        for (b, i) in all {
            let v = i.as_value_ref();
            let defs = web_defs(*i, &num);
            if i.get_opcode() == InstructionOpcode::Phi {
                // (its own key, or one of its fields')
                let mine: Vec<(usize, Option<u32>)> = num.get(&key(v)).map(|m| (*m, None)).into_iter().chain((0..fields(type_of(v))).filter_map(|k| num.get(&pk(v, k)).map(|m| (*m, Some(k))))).collect();
                for (m, field) in mine {
                    phis[*b].push(m);
                    kill[*b].add(m);
                    let p = inkwell::values::PhiValue::try_from(*i).map_err(|_| "internal compiler error: a phi")?;
                    for k in 0..p.count_incoming() {
                        let o = operand(*i, k);
                        // SAFETY: a phi of this module
                        let from = unsafe { llc::LLVMGetIncomingBlock(v, k) };
                        let fb = bidx[&(from as usize)];
                        let ok = match field {
                            None => key(o),
                            Some(fk) => pk(o, fk),
                        };
                        match num.get(&ok) {
                            Some(&u) => {
                                out_uses[fb].add(u);
                                phi_in.entry(m).or_default().push((fb, Ok(u)));
                            }
                            // SAFETY: a value of this module
                            None if unsafe { llc::LLVMIsUndef(o) != 0 || !llc::LLVMIsAPoisonValue(o).is_null() } => {}
                            None if is_local(o) => return Ok(false),
                            None => {
                                let c = match field {
                                    None => o,
                                    // SAFETY: a constant record of this module
                                    Some(fk) => unsafe { llc::LLVMGetAggregateElement(o, fk) },
                                };
                                // SAFETY: a value of this module
                                if c.is_null() || unsafe { llc::LLVMIsUndef(c) != 0 || !llc::LLVMIsAPoisonValue(c).is_null() } {
                                    continue;
                                }
                                phi_in.entry(m).or_default().push((fb, Err(key(c))));
                                const_in.push((fb, c));
                            }
                        }
                    }
                }
                continue;
            }
            for (_, u, _) in web_uses(*i, &num) {
                if !kill[*b].has(u) {
                    gen_[*b].add(u);
                }
            }
            for m in defs {
                kill[*b].add(m);
                // (a list made by an instruction that ends its block: not
                // here)
                if i.is_terminator() {
                    return Ok(false);
                }
            }
        }
        // two constants stored at the end of one block: not unless they are
        // the same one, stored once (a block reaching the web's phi by more
        // than one edge, as a `switch` whose cases go to one block does, or
        // reaching two of them with the same list: `vm`'s loop, peeled by
        // LLVM when nothing in it calls out, entered with its empty stack
        // from one block on two edges)
        let mut seen: HashMap<usize, K> = HashMap::new();
        for (b, c) in &const_in {
            match seen.get(b) {
                Some(k) if *k != key(*c) || !same_const_edges() => return Ok(false),
                _ => {
                    seen.insert(*b, key(*c));
                }
            }
        }
        let mut stored = HashSet::new();
        const_in.retain(|(b, _)| stored.insert(*b));
        // values that are one list (copies): a record's field and the list
        // written into it or read out of it, a record remade with other
        // fields, and phis of one block whose incoming values are one list
        // on every edge (a loop's tape carried both alone and in its state
        // record). Two of them may be live at once.
        let mut cls: Vec<usize> = (0..n).collect();
        fn root(c: &mut [usize], x: usize) -> usize {
            let mut r = x;
            while c[r] != r {
                r = c[r];
            }
            c[x] = r;
            r
        }
        let unite = |c: &mut Vec<usize>, a: usize, b: usize| {
            let (ra, rb) = (root(c, a), root(c, b));
            c[ra] = rb;
        };
        for (_, i) in all {
            let v = i.as_value_ref();
            match i.get_opcode() {
                InstructionOpcode::InsertValue => {
                    for k in 0..fields(type_of(v)) {
                        let Some(&d) = num.get(&pk(v, k)) else { continue };
                        let src = if one_index(*i) == Some(k) { key(operand(*i, 1)) } else { pk(operand(*i, 0), k) };
                        if let Some(&u) = num.get(&src) {
                            unite(&mut cls, d, u);
                        }
                    }
                }
                InstructionOpcode::ExtractValue => {
                    if let (Some(&d), Some(k)) = (num.get(&key(v)), one_index(*i))
                        && let Some(&u) = num.get(&pk(operand(*i, 0), k))
                    {
                        unite(&mut cls, d, u);
                    }
                }
                _ => {}
            }
        }
        for ps in &phis {
            for w in ps.windows(2) {
                unite(&mut cls, w[0], w[1]);
            }
        }
        for ps in phis.iter().filter(|p| p.len() > 1) {
            let edges = |m: usize| -> Vec<(usize, Result<usize, K>)> {
                let mut e = phi_in.get(&m).cloned().unwrap_or_default();
                e.sort_by_key(|x| x.0);
                e
            };
            let first = edges(ps[0]);
            for &q in &ps[1..] {
                let other = edges(q);
                if other.len() != first.len() {
                    return Ok(false);
                }
                for ((b1, x1), (b2, x2)) in first.iter().zip(&other) {
                    let same = b1 == b2
                        && match (x1, x2) {
                            (Ok(a), Ok(c)) => root(&mut cls, *a) == root(&mut cls, *c),
                            (Err(a), Err(c)) => a == c,
                            _ => false,
                        };
                    if !same {
                        return Ok(false);
                    }
                }
            }
        }
        let cls: Vec<usize> = (0..n).map(|x| root(&mut cls, x)).collect();
        // whether every value live in `l` is one list with `m`
        let one = |l: &Set, m: usize| (0..n).all(|x| !l.has(x) || cls[x] == cls[m]);
        let succ: Vec<Vec<usize>> = blocks.iter().map(|b| b.get_terminator().map(|t| succs(t).iter().map(|s| bidx[&(s.as_mut_ptr() as usize)]).collect()).unwrap_or_default()).collect();
        // liveness, to a fixed point
        let mut live_in = vec![Set::new(n); nb];
        let mut live_out = vec![Set::new(n); nb];
        let mut changed = true;
        while changed {
            changed = false;
            for b in (0..nb).rev() {
                let mut o = out_uses[b].clone();
                for s in &succ[b] {
                    o.union(&live_in[*s]);
                }
                let mut li = o.clone();
                for w in 0..li.0.len() {
                    li.0[w] &= !kill[b].0[w];
                }
                li.union(&gen_[b]);
                if li != live_in[b] || o != live_out[b] {
                    live_in[b] = li;
                    live_out[b] = o;
                    changed = true;
                }
            }
        }
        // no two needed at once: at each def, nothing else live after it
        for (b, bb) in blocks.iter().enumerate() {
            let mut l = live_out[b].clone();
            for i in insts(*bb).into_iter().rev() {
                if i.get_opcode() == InstructionOpcode::Phi {
                    continue;
                }
                for m in web_defs(i, &num) {
                    if !one(&l, m) {
                        return Ok(false);
                    }
                    l.del(m);
                }
                for (_, u, _) in web_uses(i, &num) {
                    l.add(u);
                }
            }
            if let Some(&p) = phis[b].first() {
                for &q in &phis[b] {
                    l.del(q);
                }
                if !one(&l, p) {
                    return Ok(false);
                }
                l.del(p);
            }
            if b == 0
                && let Some(&a) = params.first()
            {
                if !one(&l, a) {
                    return Ok(false);
                }
                l.del(a);
            }
        }
        for (b, _) in &const_in {
            if !live_out[*b].empty() {
                return Ok(false);
            }
        }
        // the slot, and each value's reads and writes through it
        // (a list of the web, not a record's field)
        let first = *members.iter().find(|k| *k >> 56 == 0).ok_or("internal compiler error: a web of records only")? as LLVMValueRef;
        // SAFETY: a value of this module, of an array type
        let at = unsafe { inkwell::types::ArrayType::new(type_of(first)) };
        let el = at.get_element_type();
        let i64t = self.ctx.i64_type();
        let b = self.ctx.create_builder();
        let entry = f.get_first_basic_block().ok_or("internal compiler error: no entry")?;
        match entry.get_first_instruction() {
            Some(i) => b.position_before(&i),
            None => b.position_at_end(entry),
        }
        let slot = b.build_alloca(at, "tape").s()?;
        let elem = |b: &inkwell::builder::Builder<'ctx>, i: IntValue<'ctx>| -> R<PointerValue<'ctx>> {
            // SAFETY: the index was checked against the list's length
            unsafe { b.build_in_bounds_gep(at, slot, &[i64t.const_zero(), i], "").s() }
        };
        let ci = |k: u32| i64t.const_int(k as u64, false);
        for p in f.get_param_iter() {
            if num.contains_key(&key(p.as_value_ref())) {
                b.build_store(slot, p).s()?;
            }
            let pv = p.as_value_ref();
            for k in 0..fields(type_of(pv)) {
                if num.contains_key(&pk(pv, k)) {
                    let x = b.build_extract_value(p.into_struct_value(), k, "").s()?;
                    b.build_store(slot, x).s()?;
                }
            }
        }
        for (blk, c) in &const_in {
            let t = blocks[*blk].get_terminator().ok_or("internal compiler error: a block without an end")?;
            b.position_before(&t);
            // SAFETY: a constant of this module, of the list's type
            let cv = unsafe { inkwell::values::ArrayValue::new(*c) };
            b.build_store(slot, cv).s()?;
        }
        let mut dead: Vec<InstructionValue<'ctx>> = Vec::new();
        for (_, i) in all {
            let v = i.as_value_ref();
            // a record carrying the list: its field holds what the slot
            // does. Given whole to something else (a call, a store, a
            // return): the field filled from the slot before it
            if i.get_opcode() != InstructionOpcode::Phi {
                for (oi, _, field) in web_uses(*i, &num) {
                    let Some(k) = field else { continue };
                    let passes = match i.get_opcode() {
                        InstructionOpcode::InsertValue => oi == 0,
                        InstructionOpcode::ExtractValue => one_index(*i) == Some(k),
                        _ => false,
                    };
                    if passes {
                        continue;
                    }
                    b.position_before(i);
                    let whole = b.build_load(at, slot, "").s()?;
                    // SAFETY: a record of this module
                    let r = unsafe { inkwell::values::StructValue::new(operand(*i, oi)) };
                    let filled = b.build_insert_value(r, whole, k, "").s()?;
                    i.set_operand(oi, filled.into_struct_value());
                }
            }
            let fields_mine: Vec<u32> = (0..fields(type_of(v))).filter(|k| num.contains_key(&pk(v, *k))).collect();
            if !fields_mine.is_empty() {
                match i.get_opcode() {
                    // (its fields come from the records it joins)
                    InstructionOpcode::Phi => {}
                    InstructionOpcode::InsertValue => {
                        let at_k = one_index(*i);
                        for &k in &fields_mine {
                            if at_k != Some(k) {
                                continue;
                            }
                            // the list written into the field: in the slot
                            // already when it is the web's, else stored
                            let x = operand(*i, 1);
                            if num.contains_key(&key(x)) {
                                i.set_operand(1, at.get_poison());
                            } else {
                                let next = i.get_next_instruction().ok_or("internal compiler error: a record at a block's end")?;
                                b.position_before(&next);
                                // SAFETY: a value of the list's type
                                b.build_store(slot, unsafe { inkwell::values::ArrayValue::new(x) }).s()?;
                            }
                        }
                    }
                    // made some other way (a call's result, a load): its
                    // field stored after it
                    _ => {
                        let next = i.get_next_instruction().ok_or("internal compiler error: a record at a block's end")?;
                        b.position_before(&next);
                        // SAFETY: an instruction of a struct type
                        let r = unsafe { inkwell::values::StructValue::new(v) };
                        for &k in &fields_mine {
                            let x = b.build_extract_value(r, k, "").s()?;
                            b.build_store(slot, x).s()?;
                        }
                    }
                }
                continue;
            }
            let mine = num.contains_key(&key(v));
            // (the list read out of a record's field: what the slot holds)
            if mine && i.get_opcode() == InstructionOpcode::ExtractValue && fields(type_of(operand(*i, 0))) > 0 {
                dead.push(*i);
                continue;
            }
            let base_mine = i.get_num_operands() > 0 && num.contains_key(&key(operand(*i, 0)));
            match (i.get_opcode(), marker(*i)) {
                (InstructionOpcode::Phi, _) if mine => dead.push(*i),
                (InstructionOpcode::Call, Some(true)) if mine && base_mine => {
                    b.position_before(i);
                    // SAFETY: the marker's index and value operands
                    let (ix, x) = unsafe { (IntValue::new(operand(*i, 1)), BasicValueEnum::new(operand(*i, 2))) };
                    let st = b.build_store(elem(&b, ix)?, x).s()?;
                    self.tape_tag(st)?;
                    dead.push(*i);
                }
                (InstructionOpcode::Call, Some(false)) if base_mine => {
                    b.position_before(i);
                    // SAFETY: the marker's index operand
                    let ix = unsafe { IntValue::new(operand(*i, 1)) };
                    let x = b.build_load(el, elem(&b, ix)?, "").s()?;
                    self.tape_tag(x)?;
                    // SAFETY: values of the same type
                    unsafe { llc::LLVMReplaceAllUsesWith(v, x.as_value_ref()) };
                    dead.push(*i);
                }
                (InstructionOpcode::InsertValue, _) if mine && base_mine => {
                    b.position_before(i);
                    // SAFETY: an insertvalue into an array: one index
                    let k = unsafe { *llc::LLVMGetIndices(v) };
                    // SAFETY: its value operand
                    let x = unsafe { BasicValueEnum::new(operand(*i, 1)) };
                    let st = b.build_store(elem(&b, ci(k))?, x).s()?;
                    self.tape_tag(st)?;
                    dead.push(*i);
                }
                (InstructionOpcode::ExtractValue, _) if base_mine => {
                    // SAFETY: an extractvalue from an array of numbers: one index
                    let k = unsafe { *llc::LLVMGetIndices(v) };
                    b.position_before(i);
                    let x = b.build_load(el, elem(&b, ci(k))?, "").s()?;
                    self.tape_tag(x)?;
                    // SAFETY: values of the same type
                    unsafe { llc::LLVMReplaceAllUsesWith(v, x.as_value_ref()) };
                    dead.push(*i);
                }
                _ => {
                    // made some other way: stored whole after it
                    if mine {
                        let next = i.get_next_instruction().ok_or("internal compiler error: a list at a block's end")?;
                        b.position_before(&next);
                        // SAFETY: an instruction of the list's type
                        let av = unsafe { inkwell::values::ArrayValue::new(v) };
                        b.build_store(slot, av).s()?;
                    }
                    // given whole to something else: loaded whole before it
                    if i.get_opcode() != InstructionOpcode::Phi {
                        for k in 0..i.get_num_operands() {
                            if num.contains_key(&key(operand(*i, k))) {
                                // (a field of a record no one reads: none;
                                // nor one of a record the web carries)
                                if k == 1 && i.get_opcode() == InstructionOpcode::InsertValue && (field_dead(v) || fields(type_of(v)) > 0 && one_index(*i).is_some_and(|fk| !num.contains_key(&pk(v, fk)))) {
                                    i.set_operand(k, at.get_poison());
                                    continue;
                                }
                                b.position_before(i);
                                let whole = b.build_load(at, slot, "").s()?;
                                i.set_operand(k, whole);
                            }
                        }
                    }
                }
            }
        }
        // the web's own instructions, their uses all rewritten: gone
        for i in &dead {
            let p = at.get_poison();
            if num.contains_key(&key(i.as_value_ref())) {
                // SAFETY: values of the same type
                unsafe { llc::LLVMReplaceAllUsesWith(i.as_value_ref(), p.as_value_ref()) };
            }
        }
        for i in dead {
            i.erase_from_basic_block();
        }
        Ok(true)
    }

    /// A number of a list's stack slot read or written: marked "tape"
    /// (TBAA), memory no value on the heap shares, so a loop writing its
    /// tape still keeps the headers of the lists it reads in registers.
    /// Only these reads and writes are marked: the slot's whole loads and
    /// stores are not, and an unmarked access may touch anything.
    fn tape_tag<T: AsValueRef + Copy>(&self, v: T) -> R<()> {
        if facts_on("tape") {
            self.tbaa(v, "tape")?;
        }
        Ok(())
    }

    /// The markers left in `f`, as the selects they stand for (a read of a
    /// long list on 64-bit ARM: through a stack copy, one load).
    fn expand(&self, f: FunctionValue<'ctx>) -> R<()> {
        let b = self.ctx.create_builder();
        let i64t = self.ctx.i64_type();
        for bb in f.get_basic_blocks() {
            for i in insts(bb) {
                let Some(put) = marker(i) else { continue };
                b.position_before(&i);
                // SAFETY: the marker's operands: the list, the index (and
                // the value)
                let arr = unsafe { inkwell::values::ArrayValue::new(operand(i, 0)) };
                let ix = unsafe { IntValue::new(operand(i, 1)) };
                let n = arr.get_type().len();
                let konst = ix.get_zero_extended_constant().filter(|k| *k < n as u64);
                let new: BasicValueEnum<'ctx> = if put {
                    let x = unsafe { BasicValueEnum::new(operand(i, 2)) };
                    if let Some(k) = konst {
                        b.build_insert_value(arr, x, k as u32, "").s()?.into_array_value().into()
                    } else {
                        let mut out = arr;
                        for k in 0..n {
                            let is_k = b.build_int_compare(IntPredicate::EQ, ix, i64t.const_int(k as u64, false), "").s()?;
                            let old = b.build_extract_value(arr, k, "").s()?;
                            let y = b.build_select(is_k, x, old, "").s()?;
                            out = b.build_insert_value(out, y, k, "").s()?.into_array_value();
                        }
                        out.into()
                    }
                } else if let Some(k) = konst {
                    b.build_extract_value(arr, k as u32, "").s()?
                } else if arr.is_const() {
                    // a list known when compiling (a table): a constant of
                    // the program, one load
                    let g = self.module.add_global(arr.get_type(), None, "table");
                    g.set_linkage(inkwell::module::Linkage::Private);
                    g.set_constant(true);
                    g.set_unnamed_addr(true);
                    g.set_initializer(&arr);
                    let p = self.gaddr(g);
                    let at = unsafe { b.build_in_bounds_gep(arr.get_type(), p, &[i64t.const_zero(), ix], "").s()? };
                    b.build_load(arr.get_type().get_element_type(), at, "").s()?
                } else if n >= DYN_IN_MEMORY && self.arm64() {
                    let entry = f.get_first_basic_block().ok_or("internal compiler error: no entry")?;
                    let tmp = self.ctx.create_builder();
                    match entry.get_first_instruction() {
                        Some(x) => tmp.position_before(&x),
                        None => tmp.position_at_end(entry),
                    }
                    let slot = tmp.build_alloca(arr.get_type(), "dyn_list").s()?;
                    b.build_store(slot, arr).s()?;
                    let at = unsafe { b.build_in_bounds_gep(arr.get_type(), slot, &[i64t.const_zero(), ix], "").s()? };
                    b.build_load(arr.get_type().get_element_type(), at, "").s()?
                } else {
                    let mut x = b.build_extract_value(arr, 0, "").s()?;
                    for k in 1..n {
                        let is_k = b.build_int_compare(IntPredicate::EQ, ix, i64t.const_int(k as u64, false), "").s()?;
                        let y = b.build_extract_value(arr, k, "").s()?;
                        x = b.build_select(is_k, y, x, "").s()?;
                    }
                    x
                };
                // SAFETY: values of the same type
                unsafe { llc::LLVMReplaceAllUsesWith(i.as_value_ref(), new.as_value_ref()) };
                i.erase_from_basic_block();
            }
        }
        Ok(())
    }
}

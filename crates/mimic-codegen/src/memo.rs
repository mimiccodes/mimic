//! Pure functions remembered: a function with no effects whose arguments
//! are integers or truth values of a small range known when compiling
//! (elems.rs's parameter facts), giving a number or a truth value, and
//! doing real work (a loop, a list made, recursion), keeps a table of its
//! results, one entry for each argument it can be given. The first call
//! with an argument works and fills its entry; later calls read it.
//! 2,000 calls of a 50,000-step function with 4 different arguments run
//! the function 4 times.
//!
//! Each function's LLVM body is left as it is; a wrapper of the same type
//! takes every use of it (calls, recursive ones included, and the
//! function used as a value) and calls the body on a miss.
//!
//! Safe from parallel maps without a lock: an entry's value is written
//! (atomically) before its flag (release), read after the flag (acquire).
//! Two threads missing at once both work and write the same value. An
//! argument outside the table (a fact that should not happen) calls the
//! body. Results kept are numbers and truth values only: nothing a caller
//! owns, changes or frees.

use super::*;
use inkwell::AtomicOrdering;
use inkwell::values::BasicValue;

/// The most entries a table has.
const MEMO_MAX: u64 = 4096;

impl<'ctx, 'p> Cg<'ctx, 'p> {
    /// Every defined function that qualifies gets its table (see the top).
    pub(crate) fn memo_pure(&mut self) -> R<()> {
        let knob = std::env::var("MIMIC_MEMO").unwrap_or_default();
        if knob == "0" {
            return Ok(());
        }
        let mut cands: Vec<(String, Key, FunctionValue<'ctx>)> = self
            .fns
            .iter()
            .filter(|((_, kind), f)| !matches!(kind, Kind::NetWrap) && f.count_basic_blocks() > 0)
            .map(|((k, _), f)| (f.get_name().to_string_lossy().into_owned(), k.clone(), *f))
            .collect();
        cands.sort_by(|a, b| a.0.cmp(&b.0));
        let mut heavy: HashMap<FnId, bool> = HashMap::new();
        for (name, k, fv) in cands {
            let Some(dims) = self.memo_dims(&k, &mut heavy)? else { continue };
            if knob == "1" {
                eprintln!("memo: {} {:?}", self.p.fn_path(k.0).join("::"), dims);
            }
            self.memo_wrap(&name, fv, &dims)?;
        }
        Ok(())
    }

    /// The (lowest, count) of each argument when the specialisation `k`
    /// qualifies.
    fn memo_dims(&self, k: &Key, heavy: &mut HashMap<FnId, bool>) -> R<Option<Vec<(i64, u64)>>> {
        let fid = k.0;
        let FnKind::User(d) = &self.p.fns[fid].kind else { return Ok(None) };
        if d.export_c || !self.purity.fns.get(fid).copied().unwrap_or(false) || self.purity.fn_params.get(fid).is_some_and(|u| u.iter().any(|x| *x)) {
            return Ok(None);
        }
        let spec = self.spec(k)?;
        if !matches!(spec.ret, Ty::I64 | Ty::F64 | Ty::Bool | Ty::I32 | Ty::F32 | Ty::Int(_)) || spec.params.len() != d.params.len() {
            return Ok(None);
        }
        let mut dims = Vec::new();
        let mut size: u64 = 1;
        for (i, t) in spec.params.iter().enumerate() {
            let (lo, hi) = match t {
                Ty::Bool => (0, 1),
                Ty::I64 => match self.elems.get(crate::elems::FKey::Num(fid, i)) {
                    Some(r) => r,
                    None => return Ok(None),
                },
                _ => return Ok(None),
            };
            let Some(n) = hi.checked_sub(lo).and_then(|x| u64::try_from(x).ok()).and_then(|x| x.checked_add(1)) else { return Ok(None) };
            size = match size.checked_mul(n) {
                Some(s) if s <= MEMO_MAX => s,
                _ => return Ok(None),
            };
            dims.push((lo, n));
        }
        if !self.memo_heavy(fid, heavy, &mut Vec::new()) {
            return Ok(None);
        }
        Ok(Some(dims))
    }

    /// Whether a call of `f` is real work: it reaches a loop (`while`, a
    /// map, a reduction, `evolve`, `settle` …), makes a list, or calls
    /// itself, directly or through the functions it calls.
    fn memo_heavy(&self, f: FnId, memo: &mut HashMap<FnId, bool>, path: &mut Vec<FnId>) -> bool {
        if let Some(h) = memo.get(&f) {
            return *h;
        }
        if path.contains(&f) || path.len() > 16 {
            return true;
        }
        let FnKind::User(d) = &self.p.fns[f].kind else { return false };
        let module = self.p.fns[f].module;
        let mut found = has_while(&d.body);
        let mut callees = Vec::new();
        d.body.walk(&mut |x| match &x.kind {
            ExprKind::Prim { prim, .. } if !matches!(prim, Prim::Len | Prim::Shape | Prim::Max | Prim::Min | Prim::Abs | Prim::Sqrt | Prim::Print) => found = true,
            ExprKind::Path(cp) => {
                if let Some(Resolved::Fn(g)) = self.p.lookup(module, cp)
                    && matches!(self.p.fns[g].kind, FnKind::User(_))
                {
                    callees.push(g);
                }
            }
            _ => {}
        });
        if !found {
            path.push(f);
            found = callees.into_iter().any(|g| self.memo_heavy(g, memo, path));
            path.pop();
        }
        memo.insert(f, found);
        found
    }

    /// `fv`'s uses taken by a wrapper reading and filling its table.
    fn memo_wrap(&mut self, name: &str, fv: FunctionValue<'ctx>, dims: &[(i64, u64)]) -> R<()> {
        let (i8t, i64t) = (self.ctx.i8_type(), self.ctx.i64_type());
        let w = self.module.add_function(&format!("{name}.memo"), fv.get_type(), Some(Linkage::Internal));
        fv.replace_all_uses_with(w);
        let size: u64 = dims.iter().map(|d| d.1).product();
        let rt = fv.get_type().get_return_type().ok_or("internal compiler error: memo of nothing")?;
        // (kept as an integer of the result's width: atomics on any)
        let bits = match rt {
            BasicTypeEnum::IntType(t) if t.get_bit_width() == 1 => 8,
            BasicTypeEnum::IntType(t) => t.get_bit_width(),
            BasicTypeEnum::FloatType(t) => {
                if t == self.ctx.f32_type() {
                    32
                } else {
                    64
                }
            }
            _ => return Err("internal compiler error: memo of a value that is not a number".into()),
        };
        let et = match bits {
            8 => i8t,
            32 => self.ctx.i32_type(),
            _ => i64t,
        };
        let global = |cg: &Self, t: inkwell::types::ArrayType<'ctx>, suffix: &str| {
            let g = cg.module.add_global(t, None, &format!("{name}.memo.{suffix}"));
            g.set_linkage(Linkage::Private);
            g.set_initializer(&t.const_zero());
            g
        };
        let vals = global(self, et.array_type(size as u32), "vals").as_pointer_value();
        let flags = global(self, i8t.array_type(size as u32), "set").as_pointer_value();
        let saved = self.b.get_insert_block();
        let entry = self.ctx.append_basic_block(w, "entry");
        let look = self.ctx.append_basic_block(w, "look");
        let got = self.ctx.append_basic_block(w, "got");
        let miss = self.ctx.append_basic_block(w, "miss");
        let plain = self.ctx.append_basic_block(w, "plain");
        self.b.position_at_end(entry);
        let args: Vec<BasicMetadataValueEnum<'ctx>> = w.get_param_iter().map(|a| a.into()).collect();
        // the entry: Σ (argument − lowest) × the entries after it; each
        // argument checked to be in its range
        let mut idx = i64t.const_zero();
        let mut inside = self.ctx.bool_type().const_int(1, false);
        for (i, (lo, n)) in dims.iter().enumerate() {
            let a = w.get_nth_param(i as u32).unwrap().into_int_value();
            let a = if a.get_type().get_bit_width() < 64 { self.b.build_int_z_extend(a, i64t, "").s()? } else { a };
            let off = self.b.build_int_sub(a, i64t.const_int(*lo as u64, true), "").s()?;
            let ok = self.b.build_int_compare(IntPredicate::ULT, off, i64t.const_int(*n, false), "").s()?;
            inside = self.b.build_and(inside, ok, "").s()?;
            idx = self.b.build_int_mul(idx, i64t.const_int(*n, false), "").s()?;
            idx = self.b.build_int_add(idx, off, "").s()?;
        }
        self.b.build_conditional_branch(inside, look, plain).s()?;
        self.b.position_at_end(look);
        let fp = unsafe { self.b.build_in_bounds_gep(i8t, flags, &[idx], "").s()? };
        let f = self.b.build_load(i8t, fp, "set").s()?;
        let fi = f.as_instruction_value().unwrap();
        fi.set_alignment(1).map_err(|e| e.to_string())?;
        fi.set_atomic_ordering(AtomicOrdering::Acquire).map_err(|e| e.to_string())?;
        let hit = self.b.build_int_compare(IntPredicate::NE, f.into_int_value(), i8t.const_zero(), "").s()?;
        let vp = unsafe { self.b.build_in_bounds_gep(et, vals, &[idx], "").s()? };
        self.b.build_conditional_branch(hit, got, miss).s()?;
        let align = bits / 8;
        // a hit: the value written before the flag
        self.b.position_at_end(got);
        let v = self.b.build_load(et, vp, "kept").s()?;
        let vi = v.as_instruction_value().unwrap();
        vi.set_alignment(align).map_err(|e| e.to_string())?;
        vi.set_atomic_ordering(AtomicOrdering::Monotonic).map_err(|e| e.to_string())?;
        let v = self.memo_from(v.into_int_value(), rt)?;
        self.b.build_return(Some(&v)).s()?;
        // a miss: worked, the value kept, then the flag set
        self.b.position_at_end(miss);
        let r = self.b.build_call(fv, &args, "").s()?.try_as_basic_value().basic().ok_or("internal compiler error: memo call")?;
        let bitsv = self.memo_to(r, et)?;
        let st = self.b.build_store(vp, bitsv).s()?;
        st.set_alignment(align).map_err(|e| e.to_string())?;
        st.set_atomic_ordering(AtomicOrdering::Monotonic).map_err(|e| e.to_string())?;
        let sf = self.b.build_store(fp, i8t.const_int(1, false)).s()?;
        sf.set_alignment(1).map_err(|e| e.to_string())?;
        sf.set_atomic_ordering(AtomicOrdering::Release).map_err(|e| e.to_string())?;
        self.b.build_return(Some(&r)).s()?;
        // outside the table
        self.b.position_at_end(plain);
        let r = self.b.build_call(fv, &args, "").s()?.try_as_basic_value().basic().ok_or("internal compiler error: memo call")?;
        self.b.build_return(Some(&r)).s()?;
        if let Some(bb) = saved {
            self.b.position_at_end(bb);
        }
        Ok(())
    }

    /// A result as the integer its table keeps.
    fn memo_to(&self, r: BasicValueEnum<'ctx>, et: inkwell::types::IntType<'ctx>) -> R<IntValue<'ctx>> {
        Ok(match r {
            BasicValueEnum::IntValue(x) if x.get_type().get_bit_width() < et.get_bit_width() => self.b.build_int_z_extend(x, et, "").s()?,
            BasicValueEnum::IntValue(x) => x,
            BasicValueEnum::FloatValue(x) => self.b.build_bit_cast(x, et, "").s()?.into_int_value(),
            _ => return Err("internal compiler error: memo of a value that is not a number".into()),
        })
    }

    /// The integer a table keeps as the result's type.
    fn memo_from(&self, v: IntValue<'ctx>, rt: BasicTypeEnum<'ctx>) -> R<BasicValueEnum<'ctx>> {
        Ok(match rt {
            BasicTypeEnum::IntType(t) if t.get_bit_width() < v.get_type().get_bit_width() => self.b.build_int_truncate(v, t, "").s()?.into(),
            BasicTypeEnum::IntType(_) => v.into(),
            BasicTypeEnum::FloatType(t) => self.b.build_bit_cast(v, t, "").s()?,
            _ => return Err("internal compiler error: memo of a value that is not a number".into()),
        })
    }
}

/// A `while` anywhere in the block, in the blocks inside its expressions
/// too.
fn has_while(b: &Block) -> bool {
    let mut found = false;
    for s in &b.stmts {
        match s {
            Stmt::While { .. } => return true,
            Stmt::LetElse { els, .. } if has_while(els) => return true,
            _ => {}
        }
    }
    b.walk(&mut |x| match &x.kind {
        ExprKind::Block(b) | ExprKind::Unsafe(b) | ExprKind::If { then: b, .. } | ExprKind::Arms { body: b, .. } => found |= has_while(b),
        _ => {}
    });
    found
}

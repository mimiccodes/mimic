//! Mimic IR: the intermediate representation between the checked syntax tree
//! and LLVM (docs/design/ir.md).
//!
//! A function is a tree of regions: each region is a list of instructions in
//! SSA form (every value is defined once) ending in the value it yields.
//! Control flow is structured: an `if` is one instruction holding a region
//! for each branch, not jumps between blocks, which keeps loops easy to find
//! and lets nets and GPU kernels be made from the same IR later.
//!
//! The compiler moves onto it one function at a time: [`lower::function`]
//! lowers what it covers and returns `None` for anything else, which then
//! takes today's code generator. This first step covers functions of plain
//! numbers and truth values: literals, parameters, `let`, arithmetic and
//! comparisons, `and`/`or`, `if` and calls.

pub mod lower;

/// `MIMIC_IR=why`: say why each function the IR does not cover stays on the
/// old path.
pub fn why() -> bool {
    static WHY: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *WHY.get_or_init(|| std::env::var("MIMIC_IR").as_deref() == Ok("why"))
}

/// Whether a function returning a tuple on the heap from its branches is
/// the IR's (`MIMIC_IR_BRANCH_PARTS=0`: not, to compare).
pub fn branch_parts() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("MIMIC_IR_BRANCH_PARTS").as_deref() != Ok("0"))
}

/// Whether a loop over a tuple on the heap keeps it as its parts
/// (`MIMIC_PARTS_STATES=0`: not, to compare).
pub fn parts_states() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("MIMIC_PARTS_STATES").as_deref() != Ok("0"))
}

/// Whether a loop's step that calls a user function has its body lowered
/// in place (`MIMIC_INLINE_STEPS=0`: not, to compare).
pub fn inline_steps() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("MIMIC_INLINE_STEPS").as_deref() != Ok("0"))
}

/// Whether a call handing a list to a small user function, or given one by
/// it, has the function's body lowered in place, so the passes after
/// lowering (fusion, ownership, escape, ranges) see through the call
/// (`MIMIC_INLINE=0`: not, to compare).
pub fn inline_calls() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("MIMIC_INLINE").as_deref() != Ok("0"))
}

/// Whether an `if` (a `match`) one branch of which only stops the program
/// is lowered as a test, then the other branch (`MIMIC_STOP_BRANCHES=0`:
/// not, the function left to the old path, to compare).
pub fn stop_branches() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("MIMIC_STOP_BRANCHES").as_deref() != Ok("0"))
}

/// Whether views of bytes go across calls and are read whole where they
/// stand ([`views`]; `MIMIC_BYTE_VIEWS=0`: not, slices only measured and
/// indexed read in place, to compare).
/// Whether the IR keeps texts only looked into as views, as the old path
/// does ([`Ty::View`]; `MIMIC_IR_TEXT_VIEWS=0`: not, to compare).
pub fn text_views_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("MIMIC_IR_TEXT_VIEWS").as_deref() != Ok("0"))
}

/// Whether the IR holds single `f32` values ([`Ty::F32`];
/// `MIMIC_IR_F32=0`: not, to compare).
pub fn f32_scalars() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("MIMIC_IR_F32").as_deref() != Ok("0"))
}

/// Whether the IR holds single complex numbers ([`Ty::Cplx`];
/// `MIMIC_IR_COMPLEX=0`: not, to compare).
pub fn complex_scalars() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("MIMIC_IR_COMPLEX").as_deref() != Ok("0"))
}

pub fn byte_views_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("MIMIC_BYTE_VIEWS").as_deref() != Ok("0"))
}

/// Whether slices of lists of numbers other than bytes are views too, as
/// slices of bytes are ([`views`]; `MIMIC_LIST_VIEWS=0`: bytes only, to
/// compare). Off with the byte views.
pub fn list_views_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| byte_views_on() && std::env::var("MIMIC_LIST_VIEWS").as_deref() != Ok("0"))
}

/// Whether loops may keep a record's fields or a list's length in
/// registers (`MIMIC_REG_LOOPS=0`: not, to compare; `rec=0`: lists only).
pub fn reg_loops() -> (bool, bool) {
    static ON: std::sync::OnceLock<(bool, bool)> = std::sync::OnceLock::new();
    *ON.get_or_init(|| match std::env::var("MIMIC_REG_LOOPS").as_deref() {
        Ok("0") => (false, false),
        Ok("rec=0") => (true, false),
        _ => (true, true),
    })
}

/// What lowering asks the code generator.
pub trait Hints {
    /// Whether `let name = value` (followed by `rest` and `tail`) is a list
    /// used only inside array expressions, which the old path fuses into
    /// those uses rather than build. `scope`: the variables in scope with
    /// their types; `lazies`: the lazy lets in scope.
    fn lazy(
        &mut self,
        name: &str,
        value: &mimic_syntax::ast::Expr,
        rest: &[mimic_syntax::ast::Stmt],
        tail: Option<&mimic_syntax::ast::Expr>,
        scope: &[(String, Ty)],
        lazies: &[(String, *const mimic_syntax::ast::Expr)],
    ) -> bool;

    /// Whether the old path computes `let name = value` only where it is
    /// read, on the right of an `and` / `or` (a lazy `let`): a function
    /// holding one stays on the old path, so it is computed the same way.
    fn sink(&mut self, name: &str, value: &mimic_syntax::ast::Expr, rest: &[mimic_syntax::ast::Stmt], tail: Option<&mimic_syntax::ast::Expr>, scope: &[(String, Ty)]) -> bool;

    /// Whether the old path keeps a text `let` of `body`'s own statements as
    /// a view into another text (`let rest = after(u, "://")` only looked
    /// into: no text made, `view.rs`), which the IR does not do yet.
    fn text_views(&mut self, _body: &mimic_syntax::ast::Block) -> bool {
        false
    }

    /// The `let`s of `b`'s own statements (their ids) the old path keeps as
    /// views ([`Ty::View`]): a text made by a call over views or a slice,
    /// only looked into after it.
    fn view_lets_of(&mut self, _b: &mimic_syntax::ast::Block) -> Vec<usize> {
        Vec::new()
    }

    /// Whether `e` makes a text a view can stand for: a call of a function
    /// with a version over views, or a slice.
    fn view_made(&mut self, _e: &mimic_syntax::ast::Expr) -> bool {
        false
    }

    /// Whether `e` is a call of a function with a version over views one of
    /// whose texts is a constant or made by another such call or a slice
    /// (`num(after(s, "="))`): the old path hands the views along, no text
    /// made between them.
    fn view_chain(&mut self, _e: &mimic_syntax::ast::Expr) -> bool {
        false
    }

    /// Whether the old path computes `e` (a list) element by element, as
    /// part of a fused loop (`xs ¨ f` with a pure `f` on numbers).
    fn fusible(&mut self, e: &mimic_syntax::ast::Expr, scope: &[(String, Ty)], lazies: &[(String, *const mimic_syntax::ast::Expr)]) -> bool;

    /// The types of a user function's specialisation (for inlining it).
    fn spec(&mut self, key: &mimic_check::types::Key) -> Option<std::rc::Rc<mimic_check::types::Spec>>;

    /// Which parameters of a user function's specialisation it takes over
    /// (its callers hand over a reference).
    fn takes(&mut self, key: &mimic_check::types::Key) -> Vec<bool>;

    /// Which parameters of a user function's specialisation take a view of
    /// bytes in its version over views ([`views::param_views`]): empty, or
    /// one truth value a parameter. None by default.
    fn byte_views(&mut self, _key: &mimic_check::types::Key) -> Vec<bool> {
        Vec::new()
    }

    /// Whether a loop over a record of type `tid` can keep its fields in
    /// registers on this target (each a number or a list of i64).
    fn reg_record(&mut self, _tid: usize) -> bool {
        false
    }

    /// Whether the old path would run some statements of a block with
    /// these statements apart (independent calls in parallel, a call with
    /// effects as a task): the IR runs everything in order, so it leaves
    /// such a function to the old path.
    fn runs_apart(&mut self, stmts: &[mimic_syntax::ast::Stmt]) -> bool;

    /// Whether a statement of these starts a call with effects as a task
    /// (they may overlap): the old path's, so the function is left to it.
    fn starts_task(&mut self, stmts: &[mimic_syntax::ast::Stmt]) -> bool;

    /// The calls a run of independent `let`s at the start of `stmts` binds,
    /// when the old path runs them in parallel (fork-join, two or more);
    /// else none. The IR embeds them, the first embedding starting them all
    /// ([`Op::Embed`]'s `fork`).
    fn fork_run(&mut self, _stmts: &[mimic_syntax::ast::Stmt]) -> Vec<*const mimic_syntax::ast::Expr> {
        Vec::new()
    }

    /// Lowering enters (`Some`) or leaves (`None`) the body of a function
    /// inlined as a computation: until it leaves, the questions above are
    /// about that body's syntax, with its types.
    fn enter(&mut self, _at: Option<(mimic_check::FnId, std::rc::Rc<mimic_check::types::Spec>)>) {}

    /// Whether a function of the program, or an expression (in the body of
    /// function `at`, of types `spec`), is free of effects and keeps
    /// nothing: nothing it does can hold a list it is lent past its end (a
    /// channel's send, a task, a screen's rows kept for the next frame), so
    /// a list lent to it may live on the caller's stack ([`escape`]). No by
    /// default.
    fn pure_fn(&mut self, _f: mimic_check::FnId) -> bool {
        false
    }

    /// `--verify-opt` ([`verify_opt`]): whether `e` is a number the code
    /// generator's facts prove a byte where it is written into a list
    /// (checked there to be one). No by default.
    fn verify_byte(&mut self, _e: &mimic_syntax::ast::Expr) -> bool {
        false
    }
    fn pure_expr(&mut self, _at: mimic_check::FnId, _spec: &std::rc::Rc<mimic_check::types::Spec>, _e: &mimic_syntax::ast::Expr) -> bool {
        false
    }

    /// Whether the call at `site` (in the body of function `at`, of types
    /// `spec`) may lend its argument `i`, a list of numbers, from the
    /// caller's stack: the callee only reads it and keeps nothing of it,
    /// whatever it gives ([`escape`]). No by default.
    fn lends(&mut self, _at: mimic_check::FnId, _spec: &std::rc::Rc<mimic_check::types::Spec>, _site: usize, _i: usize) -> bool {
        false
    }

    /// The elements of the block a caller may provide for what the call at
    /// `site` (in the body of `at`, of types `spec`) gives: the callee's
    /// [`Function::ret_block`], when it is called as an ordinary function
    /// ([`escape`]). None by default.
    fn ret_block(&mut self, _at: mimic_check::FnId, _spec: &std::rc::Rc<mimic_check::types::Spec>, _site: usize) -> Option<u64> {
        None
    }

    /// Whether a call of function `f` may lead to another call of it before
    /// it returns (recursion, direct or through others, or through a
    /// function value): its frames would each hold their stack lists
    /// ([`escape`]). Yes by default.
    fn in_cycle(&mut self, _f: mimic_check::FnId) -> bool {
        true
    }

    /// The bytes of lists a function may keep on its stack on this target
    /// ([`escape`]); none by default.
    fn stack_budget(&mut self) -> u64 {
        0
    }
}
/// Whether compiling `f` from its IR gains anything over the old path. A
/// function the IR covers whole always does (it may sink work into
/// branches); one that leaves expressions to the old path (embedded) only
/// when it also does what the old path cannot: change a record or list in
/// place, build or read records, fuse array work (more than a lambda map the
/// old path builds the same way), index, take over a
/// parameter, hand a value over to a call, or pass a short list or record in
/// registers (unless its body passes lists from one embedded expression to
/// another). Otherwise its embeds only lend
/// their variables (the old path would move them at their last use: `head +
/// "\r\n"` appends in place there; [`own`] moves lists, records and such
/// text into them at their last use) and copy what they read in registers.
/// Since 0.4.8 ([`embed_all`]) a function only of embedded expressions is
/// the IR's too, one handing lists from one to another as well: what made
/// `csv`'s and `json`'s `main` slower that way (8% and 5% more
/// instructions) was their lists of texts and records moved into the last
/// expression reading them and freed value by value just before the exit,
/// which `main` no longer does (the code generator's `ir_exit_top`).
pub fn worth(f: &Function) -> bool {
    worth_as(f, embed_all())
}

/// [`worth`], with [`embed_all`] as `all` says: `false` gives what it was
/// before 0.4.8 (whether the function does anything the old path cannot).
pub fn worth_as(f: &Function, all: bool) -> bool {
    /// `lists`: the embedded expressions' results that are lists
    fn scan(r: &Region, embeds: &mut bool, work: &mut bool, lists: &mut Vec<Val>, chained: &mut bool) {
        for i in &r.insts {
            match &i.op {
                Op::Embed { uses, .. } => {
                    *embeds = true;
                    // (a list from one embedded expression read by another)
                    if uses.iter().any(|u| lists.contains(&u.1)) {
                        *chained = true;
                    }
                    if matches!(i.ty, Ty::List(_) | Ty::Agg(_)) {
                        lists.push(i.dst);
                    }
                }
                // (a map that is only a lambda over a range, `⍳ n ¨ (i => …)`:
                // the old path's engine builds it the same way)
                Op::Map(Tree::Ast { .. }) => {}
                // (a loop counts by what its step does: one that only calls
                // a function the old path compiles gains nothing here, and
                // the old path compiling it with the rest fuses across it,
                // as `nbody`'s `main` showed)
                Op::Take(_) | Op::With { .. } | Op::Put { .. } | Op::Push { .. } | Op::Concat { .. } | Op::Join(_) | Op::Record { .. } | Op::Field { .. } | Op::Map(_) | Op::Reduce(..) | Op::Index(..) | Op::TextIs(..) | Op::Route(..) | Op::RouteSpans(..) | Op::RouteCap(..) => *work = true,
                // (a short list in registers read or changed at an index:
                // the old path does that in registers too; with nothing
                // else left to it, the function is the IR's anyway. Counted
                // as work, nbody's `main`, `put(vx, 0, …)` on its velocities,
                // left the old path and its fusion: 10% slower on x86)
                Op::Call { moves, .. } if moves.iter().any(|m| *m) => *work = true,
                _ => {}
            }
            for g in i.op.regions() {
                scan(g, embeds, work, lists, chained);
            }
        }
    }
    let (mut embeds, mut work, mut chained) = (false, false, false);
    scan(&f.body, &mut embeds, &mut work, &mut Vec::new(), &mut chained);
    // a short list or record passed or given back in registers: callers in
    // the IR skip building it on the heap. Not where the body hands lists
    // from one embedded expression to the next: the old path, compiling the
    // body whole, fuses and vectorizes across them (`nbody`'s `step`)
    let regs = f.params.iter().map(|p| p.1).chain([f.ret]).any(|t| matches!(t, Ty::Agg(_)));
    // (a list made on the stack, not the heap: what the old path cannot do.
    // Not where the body hands lists from one embedded expression to the
    // next either: `nbody`'s step, its 25 pulls on the stack but split into
    // embeddings, was 16% slower on an Intel Xeon, 5-14% faster elsewhere)
    !embeds || work || ((regs || !f.stack.is_empty()) && !chained) || all
}

/// Whether a function whose expressions are all left to the old path is
/// the IR's anyway (`MIMIC_IR_EMBED_ALL=0`: not, to compare).
pub fn embed_all() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("MIMIC_IR_EMBED_ALL").as_deref() != Ok("0"))
}

/// `mimic build --verify-opt` (MIMIC_VERIFY_OPT=1): a release build whose
/// optimisations, the same decisions, each check what they assume where
/// that is cheap (a number proven a byte is checked to be one, a view
/// handed to a function to lie inside its list), stopping the program with
/// the optimisation and the place named. For CI and the random programs,
/// not everyday builds.
pub fn verify_opt() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("MIMIC_VERIFY_OPT").as_deref() == Ok("1"))
}

/// MIMIC_DEBUG_BREAK=bytes (a comma-separated list): a wrong optimisation
/// made on purpose, for the tests that show `--verify-opt` catches it.
pub fn debug_break(what: &str) -> bool {
    std::env::var("MIMIC_DEBUG_BREAK").is_ok_and(|v| v.split(',').any(|x| x.trim() == what))
}

/// The passes [`lower`] runs over each function after lowering it, in
/// order, by the names MIMIC_IR_SKIP takes.
pub const PASSES: &[&str] = &["fuse", "append", "sink", "reuse", "fold", "join", "own", "escape"];

/// MIMIC_IR_SKIP=sink,fold: these passes of [`PASSES`] left out, each of
/// which the function is right without (`own` left out keeps every value
/// till the end of the program: right, but a debug build's leak check
/// fails). tools/fuzz.py builds a program the ways disagree on once with
/// each pass left out, to name the one the difference comes from.
pub fn skipped(pass: &str) -> bool {
    static SKIP: std::sync::OnceLock<Vec<String>> = std::sync::OnceLock::new();
    SKIP.get_or_init(|| std::env::var("MIMIC_IR_SKIP").map(|v| v.split(',').map(|x| x.trim().to_string()).filter(|x| !x.is_empty()).collect()).unwrap_or_default())
        .iter()
        .any(|x| x == pass)
}

/// Whether the IR is verified after every pass ([`verify`], and after
/// `own` [`verify_owned`]): MIMIC_IR_VERIFY=1 (`mimic build --verify-opt`
/// sets it), or a debug build of the compiler itself. With the switch, a
/// function that fails stops the build (the compiler's own mistake, named
/// with its pass); in a debug build of the compiler without it, the
/// function is compiled without the IR and the reason printed.
pub fn verify_each() -> (bool, bool) {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    let strict = *ON.get_or_init(|| std::env::var("MIMIC_IR_VERIFY").as_deref() == Ok("1"));
    (strict || cfg!(debug_assertions), strict)
}

/// Runs the pass `name` of [`PASSES`] over `f` (unless [`skipped`]) and,
/// when [`verify_each`], verifies the function after it.
pub fn run_pass(f: &mut Function, name: &'static str, pass: impl FnOnce(&mut Function)) -> Result<(), String> {
    if !skipped(name) {
        pass(f);
    }
    if verify_each().0 {
        verify(f).map_err(|e| format!("after the IR pass `{name}`: {e}"))?;
        // (drops and moves are placed by `own`: checked from it on)
        let at = PASSES.iter().position(|p| *p == name).unwrap_or(0);
        if at >= PASSES.iter().position(|p| *p == "own").unwrap_or(usize::MAX) && !skipped("own") {
            verify_owned(f).map_err(|e| format!("after the IR pass `{name}`: {e}"))?;
        }
    }
    Ok(())
}

/// Ownership as [`own`] leaves it, where it can be checked: in each region
/// a value released (`drop`) or handed over (a move into a call, a record,
/// a `with`, a put, push or concat, a loop's start) is not read again
/// there, nor released or handed over twice; and a loop's step or `until`
/// releases or hands over nothing defined outside the loop (it runs again).
pub fn verify_owned(f: &Function) -> Result<(), String> {
    owned_region(f, &f.body)
}

/// The values `op` releases or hands over.
fn ends(op: &Op) -> Vec<Val> {
    let pick = |vs: &[Val], ms: &[bool]| vs.iter().zip(ms).filter(|(_, m)| **m).map(|(v, _)| *v).collect::<Vec<Val>>();
    match op {
        Op::Drop(v) => vec![*v],
        Op::Call { args, moves, .. } => pick(args, moves),
        Op::Record { fields, moves, .. } | Op::Pack { parts: fields, moves } => pick(fields, moves),
        Op::With { base, fields, moved, moves, .. } => {
            let fs: Vec<Val> = fields.iter().map(|f| f.1).collect();
            let mut out = pick(&fs, moves);
            if *moved {
                out.push(*base);
            }
            out
        }
        Op::Put { list, moved: true, .. } | Op::Push { list, moved: true, .. } | Op::Concat { list, moved: true, .. } | Op::MapCell { map: list, moved: true, .. } => vec![*list],
        Op::Loop { init, moved: true, .. } => vec![*init],
        Op::Embed { uses, moves, .. } => uses.iter().zip(moves).filter(|(_, m)| **m).map(|(u, _)| u.1).collect(),
        _ => Vec::new(),
    }
}

fn owned_region(f: &Function, r: &Region) -> Result<(), String> {
    let mut ended: Vec<Val> = Vec::new();
    for i in &r.insts {
        for v in i.op.operands() {
            if ended.contains(&v) {
                return Err(format!("{}: {} reads {v} after it was released or handed over", f.name, i.dst));
            }
        }
        for g in i.op.regions() {
            if let Some(v) = ended.iter().find(|v| g.mentions(**v)) {
                return Err(format!("{}: {} reads {v} inside after it was released or handed over", f.name, i.dst));
            }
            owned_region(f, g)?;
        }
        if let Op::Loop { var, index, done, step, .. } = &i.op {
            // (what the loop defines: its state, its index and its regions' values)
            let mut inside: Vec<Val> = vec![*var];
            inside.extend(*index);
            fn defs(r: &Region, out: &mut Vec<Val>) {
                for i in &r.insts {
                    out.push(i.dst);
                    for g in i.op.regions() {
                        defs(g, out);
                    }
                    if let Op::Loop { var, index, .. } = &i.op {
                        out.push(*var);
                        out.extend(*index);
                    }
                }
            }
            fn outer_end(r: &Region, inside: &[Val]) -> Option<Val> {
                for i in &r.insts {
                    if let Some(v) = ends(&i.op).into_iter().find(|v| !inside.contains(v)) {
                        return Some(v);
                    }
                    if let Some(v) = i.op.regions().into_iter().find_map(|g| outer_end(g, inside)) {
                        return Some(v);
                    }
                }
                None
            }
            for g in done.iter().chain(std::iter::once(step)) {
                defs(g, &mut inside);
            }
            if let Some(v) = done.iter().chain(std::iter::once(step)).find_map(|g| outer_end(g, &inside)) {
                return Err(format!("{}: the loop {} releases or hands over {v}, defined outside it, at every step", f.name, i.dst));
            }
        }
        for v in ends(&i.op) {
            if ended.contains(&v) {
                return Err(format!("{}: {} releases or hands over {v} a second time", f.name, i.dst));
            }
            ended.push(v);
        }
    }
    if let Some(v) = r.result
        && ended.contains(&v)
    {
        return Err(format!("{}: the region yields {v} after it was released or handed over", f.name));
    }
    Ok(())
}

/// What stops `xs ↑ n` and `xs ↓ n` when `n` is the smallest i64, whose
/// absolute value does not fit (the runtime's `count_size` says the same).
pub const COUNT_MIN: &str = "take/drop: a count of -9223372036854775808 (the smallest i64) has no size: its absolute value does not fit in an i64";

pub mod append;
pub mod assoc;
pub mod copies;
pub mod escape;
pub mod fold;
pub mod fuse;
pub mod index;
pub mod join;
pub mod own;
pub mod reuse;
pub mod sink;
pub mod views;

use mimic_syntax::ast::{BinOp, RoutePart, UnOp};
use std::fmt::{self, Write as _};

/// A list of i64: on the heap, or short and in registers.
/// Whether code may be a lot of work per call: it reaches, through the
/// functions it calls (by name, in `module`), a loop of steps (`evolve`,
/// `settle`), a scan, a matrix product, a gather, or recursion. A plain `¨`
/// or `⍳` is not: `rle`'s pairs map a run of one or two. Used to keep such
/// a function's map parallel (`flatten(⍳ n ¨ f)`: chacha20's blocks).
/// Whether the user function `f` may call itself, directly or through
/// other user functions (a call, or a function named as a value: `xs ¨ g`).
/// Lowering such a function in place would not end; a chain deeper than 16
/// counts as one.
pub fn calls_back(p: &mimic_check::Program, f: mimic_check::FnId) -> bool {
    use mimic_check::{FnKind, Resolved};
    use mimic_syntax::ast::ExprKind;
    let mut seen = vec![f];
    let mut todo = vec![(f, 0u32)];
    while let Some((g, depth)) = todo.pop() {
        let FnKind::User(d) = &p.fns[g].kind else { continue };
        let module = p.fns[g].module;
        let mut found = false;
        let mut next = Vec::new();
        d.body.walk(&mut |x| {
            if let ExprKind::Path(path) = &x.kind
                && let Some(Resolved::Fn(h)) = p.lookup(module, path)
                && matches!(p.fns[h].kind, FnKind::User(_))
            {
                if h == f {
                    found = true;
                }
                next.push(h);
            }
        });
        if found || depth > 16 {
            return true;
        }
        for h in next {
            if !seen.contains(&h) {
                seen.push(h);
                todo.push((h, depth + 1));
            }
        }
    }
    false
}

pub fn heavy_body(p: &mimic_check::Program, module: mimic_check::ModId, body: &mimic_syntax::ast::Expr) -> bool {
    use mimic_check::{FnKind, Resolved};
    use mimic_syntax::ast::ExprKind;
    use mimic_syntax::glyphs::Prim;
    type Walk<'a> = &'a dyn Fn(&mut dyn FnMut(&mimic_syntax::ast::Expr));
    fn scan(p: &mimic_check::Program, module: mimic_check::ModId, visit: Walk, path: &mut Vec<mimic_check::FnId>, done: &mut Vec<mimic_check::FnId>) -> bool {
        let mut found = false;
        let mut callees = Vec::new();
        visit(&mut |x| match &x.kind {
            ExprKind::Prim { prim: Prim::Evolve | Prim::Settle | Prim::Trail | Prim::MatMul | Prim::Gather, .. } => found = true,
            ExprKind::Call { callee, .. } => {
                if let ExprKind::Path(cp) = &callee.kind
                    && let Some(Resolved::Fn(f)) = p.lookup(module, cp)
                    && matches!(p.fns[f].kind, FnKind::User(_))
                    // (the prelude's `flatten` copies once, whatever scan
                    // it uses to place the pieces)
                    && !(p.fns[f].name == "flatten" && p.mods[p.fns[f].module].name == "prelude")
                {
                    callees.push(f);
                }
            }
            _ => {}
        });
        for f in callees {
            if found {
                break;
            }
            if path.contains(&f) || path.len() > 8 {
                return true;
            }
            if done.contains(&f) {
                continue;
            }
            let FnKind::User(d) = &p.fns[f].kind else { continue };
            path.push(f);
            found = scan(p, p.fns[f].module, &|g| d.body.walk(g), path, done);
            path.pop();
            done.push(f);
        }
        found
    }
    scan(p, module, &|g| body.walk(g), &mut Vec::new(), &mut Vec::new())
}

/// Whether a value of `v` may be put or pushed into a list of `list`: a
/// number of its kind (onto bytes also a `u8` or a truth value).
fn value_fits(v: Ty, list: Ty) -> bool {
    Some(v) == num_list(list) || (list == Ty::List(mimic_check::types::Ty::Arr(mimic_check::types::El::U8, 0)) && matches!(v, Ty::Bool | Ty::Int(mimic_check::types::Ik::U8)))
}

pub fn i64_list(t: Ty) -> bool {
    use mimic_check::types::{El, Ty as C};
    match t {
        Ty::List(C::Arr(El::I64, _)) => true,
        Ty::Agg(c) => matches!(short_list(c), Some((El::I64, _))),
        _ => false,
    }
}

/// The type of an IR value.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Ty {
    Unit,
    I64,
    F64,
    Bool,
    /// A sized whole number (i8, i16, i32, u8, u16, u32, u64): in a
    /// register of its width; its arithmetic wraps there (the code
    /// generator's `narrow_binary`).
    Int(mimic_check::types::Ik),
    /// A 32-bit float in a register: its arithmetic rounds to f32 (the
    /// code generator's `narrow_binary`, as on the old path).
    F32,
    /// A complex number in registers, its real and imaginary parts (`true`:
    /// a c64, its parts rounded to f32 after each operation, as on the old
    /// path); its arithmetic is the old path's, embedded.
    Cplx(bool),
    /// A value kept in registers: a list of 1 … 16 numbers or truth values,
    /// or a tuple or record of numbers, truth values and such lists (at
    /// most 64 numbers). The checker's type says which.
    Agg(mimic_check::types::Ty),
    /// A list on the heap (of i64, f64 or bytes): one passed in is
    /// borrowed; one a call gives (or an `if` choosing lists) is owned, and
    /// released at the end of the region that made it unless that region
    /// yields it ([`owns`]).
    List(mimic_check::types::Ty),
    /// A record on the heap (a plain record type, not generic, not kept in
    /// registers): owned or borrowed as a list is.
    Rec(mimic_check::types::Ty),
    /// A text kept as a view (`let rest = after(u, "://")` only looked
    /// into, as the old path keeps it, the code generator's view.rs): its
    /// bytes and length in another text, never made, owned by nothing.
    /// Bound by an [`Op::Embed`] and read only by embedded expressions,
    /// each of which also reads the texts it points into, so they live on
    /// past its last use.
    View,
    /// The parts of a tuple (the checker's type) a call gives, no tuple
    /// made: 2 to 4 numbers, truth values and values on the heap, each
    /// taken once by an [`Op::Part`] right after the call, and nothing else.
    /// Also the state of a loop changing values on the heap and others (an
    /// [`Op::Pack`]): each part taken once by an [`Op::Part`] in its step
    /// and after it, read by an [`Op::Get`] (borrowed) in its `done`.
    Parts(mimic_check::types::Ty),
}

impl Ty {
    /// A number or a truth value in a register (i64, f64, bool, a sized
    /// whole number).
    pub fn is_num(self) -> bool {
        matches!(self, Ty::I64 | Ty::F64 | Ty::Bool | Ty::Int(_) | Ty::F32)
    }

    /// The number type of an element kind (i64 or f64; anything else i64).
    pub fn of_el_ir(el: mimic_check::types::El) -> Ty {
        if el == mimic_check::types::El::F64 { Ty::F64 } else { Ty::I64 }
    }

    pub fn name(self) -> String {
        match self {
            Ty::Unit => "unit".into(),
            Ty::I64 => "i64".into(),
            Ty::F64 => "f64".into(),
            Ty::Bool => "bool".into(),
            Ty::Int(k) => k.name().into(),
            Ty::F32 => "f32".into(),
            Ty::Cplx(c64) => if c64 { "c64".into() } else { "c128".into() },
            Ty::Agg(t) => format!("regs {t}"),
            Ty::List(t) => format!("list {t}"),
            Ty::Rec(t) => format!("rec {t}"),
            Ty::Parts(t) => format!("parts {t}"),
            Ty::View => "view".into(),
        }
    }

    /// The IR type of a checker type, when the IR covers it (the program,
    /// for a record's fields).
    pub fn of(p: &mimic_check::Program, t: mimic_check::types::Ty) -> Option<Ty> {
        use mimic_check::types::Ty as C;
        Some(match t {
            C::Unit => Ty::Unit,
            C::I64 => Ty::I64,
            C::F64 => Ty::F64,
            C::Bool => Ty::Bool,
            C::I32 => Ty::Int(mimic_check::types::Ik::I32),
            C::Int(k) => Ty::Int(k),
            C::F32 if f32_scalars() => Ty::F32,
            C::C64 if complex_scalars() => Ty::Cplx(true),
            C::C128 if complex_scalars() => Ty::Cplx(false),
            _ if parts(p, t).is_some() => Ty::Agg(t),
            // (truth values, text, lists of text, of lists, of records, of
            // tuples and of complex numbers too: the IR moves and releases them as any
            // list; reading their elements is left to the old path)
            C::Arr(mimic_check::types::El::I64 | mimic_check::types::El::F64 | mimic_check::types::El::Bool | mimic_check::types::El::F32 | mimic_check::types::El::U8 | mimic_check::types::El::I32 | mimic_check::types::El::Int(_) | mimic_check::types::El::Char | mimic_check::types::El::Str | mimic_check::types::El::Rows(_) | mimic_check::types::El::Obj(_) | mimic_check::types::El::Tup(_) | mimic_check::types::El::C64 | mimic_check::types::El::C128, 0) => Ty::List(t),
            // (a plain record: not an instance of a generic one. A shaped
            // one, built from lists of known length, is the same record on
            // the heap: its declared type; a field read of known length is
            // left to the old path, its type not the declared one)
            C::Obj(id) if mimic_check::types::obj_args(id).is_empty() && matches!(p.types[mimic_check::types::obj_tid(id)].decl.kind, mimic_syntax::ast::TypeKind::Record(_)) => Ty::Rec(C::Obj(mimic_check::types::obj_tid(id) as u32)),
            // (an instance of a generic record, `LU[[f64 × _ × _]]`, every
            // argument known: the same record on the heap, its fields of
            // the parameters' types held as the old path holds them (see
            // [`rec_field`]). Its shape, if any, dropped as for a plain one)
            C::Obj(id) if generic_record(p, id) => Ty::Rec(mimic_check::types::obj(mimic_check::types::obj_tid(id), &mimic_check::types::obj_args(id))),
            // (a tuple holding a list or a record: a tuple on the heap, as
            // the old path makes one, its parts read as a record's fields)
            C::Tup(_) if heap_tuple(p, t).is_some() => Ty::Rec(t),
            // (an `Option` or `Result` on the heap, as the old path makes
            // one: read by `IsOk` and `Payload`, made by the old path)
            C::Obj(id) if option_or_result(p, t) => Ty::Rec(C::Obj(id)),
            // (a union of the program's own, not generic: on the heap as the
            // old path makes one, its variant read by `Tag`, its fields by
            // `Field` with the variant)
            // (one whose type arguments are not all known, `ui::text`'s
            // `Node[_]`, its message type not named by what it is given:
            // the same layout, its fields of a parameter's type boxed, so
            // `Never` and `Dyn` are one, a value of unknown type)
            C::Obj(id) if own_union(p, t) => Ty::Rec(C::Obj(if mimic_check::types::obj_args(id).is_empty() {
                mimic_check::types::obj_tid(id) as u32
            } else if mimic_check::types::obj_args(id).contains(&C::Never) {
                let args: Vec<C> = mimic_check::types::obj_args(id).iter().map(|a| if *a == C::Never { C::Dyn } else { *a }).collect();
                let C::Obj(k) = mimic_check::types::obj(mimic_check::types::obj_tid(id), &args) else { unreachable!() };
                k
            } else {
                id
            })),
            // (a map: moved and released as a record is; read by the old
            // path, changed by `Op::Put` when its key and value are of the
            // kinds [`map_put_ok`] takes)
            C::Map(_) => Ty::Rec(t),
            // (an array of rank 2 or more: a list on the heap whose header
            // points to its dimensions, moved and released as a list is;
            // its operations are the old path's, embedded)
            C::Shaped(..) => Ty::List(t),
            // (a value of a type known only when running, a list of such
            // values too: the old path's handle on the heap, moved and
            // released as a record is; everything done with it the old
            // path's, embedded. `http::json(value: any)`, `__lu`'s parts)
            C::Dyn | C::Arr(mimic_check::types::El::Dyn, 0) if dyn_values() => Ty::Rec(t),
            _ => return None,
        })
    }
}

/// Whether the IR holds values of a type known only when running
/// (`MIMIC_IR_DYN=0`: not, to compare).
pub fn dyn_values() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("MIMIC_IR_DYN").as_deref() != Ok("0"))
}

/// Whether `id` is an instance of a generic record whose every type
/// argument is known (not dynamic) and of a type the IR has.
fn generic_record(p: &mimic_check::Program, id: u32) -> bool {
    let args = mimic_check::types::obj_args(id);
    !args.is_empty()
        && matches!(p.types[mimic_check::types::obj_tid(id)].decl.kind, mimic_syntax::ast::TypeKind::Record(_))
        && args.iter().all(|a| !matches!(a, mimic_check::types::Ty::Dyn | mimic_check::types::Ty::Never) && Ty::of(p, *a).is_some())
}

/// The declared record type behind a record on the heap (`Ty::Rec`), an
/// instance of a generic one or not, and the checker's type of its field
/// `k` (a type parameter's argument for a field of that parameter).
pub fn rec_field(p: &mimic_check::Program, id: u32, k: usize) -> Option<(usize, mimic_check::types::Ty)> {
    let tid = mimic_check::types::obj_tid(id);
    let td = &p.types[tid];
    let mimic_syntax::ast::TypeKind::Record(fs) = &td.decl.kind else { return None };
    let ft = &fs.get(k)?.1;
    let t = if mimic_check::types::obj_args(id).is_empty() { mimic_check::types::ann_in(p, td.module, ft)? } else { mimic_check::types::field_type(p, tid, mimic_check::types::Ty::Obj(id), ft) };
    (!matches!(t, mimic_check::types::Ty::Dyn | mimic_check::types::Ty::Never)).then_some((tid, t))
}

/// Whether `t` is a union of the program's own (not the standard
/// library's): `type Op = Push(i64) | Add | Table([i64])`, `Tree[i64]`.
pub fn own_union(p: &mimic_check::Program, t: mimic_check::types::Ty) -> bool {
    let mimic_check::types::Ty::Obj(id) = t else { return false };
    let td = &p.types[mimic_check::types::obj_tid(id)];
    // (the standard library's too, `ui::Node[Msg]`, but for `Option` and
    // `Result`, which [`option_or_result`] takes; one with a type argument
    // not known, `Node[_]`, with [`dyn_values`])
    matches!(td.decl.kind, mimic_syntax::ast::TypeKind::Union(_))
        && (p.mods[td.module].package != "std" || (std_unions() && !matches!(td.decl.name.as_str(), "Option" | "Result") && (dyn_values() || mimic_check::types::obj_args(id).iter().all(|a| !matches!(a, mimic_check::types::Ty::Dyn | mimic_check::types::Ty::Never)))))
        && unions()
}

/// Whether the IR takes the standard library's unions as the program's own
/// (`MIMIC_IR_STD_UNIONS=0`: not, to compare).
pub fn std_unions() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("MIMIC_IR_STD_UNIONS").as_deref() != Ok("0"))
}

/// The expressions that give `e`'s value, through the blocks, `if`
/// branches and `match` arms that hand their value on (`if c { A } else
/// { match x { _ => B } }`: `A` and `B`), not into a lambda. Where a
/// `match` arm may build again the node it matched, written in place
/// (`Node(l, v, r) => if k < v { Node(insert(l, k), v, r) } else { … }`).
pub fn tail_exprs<'e>(e: &'e mimic_syntax::ast::Expr, out: &mut Vec<&'e mimic_syntax::ast::Expr>) {
    use mimic_syntax::ast::ExprKind;
    match &e.kind {
        ExprKind::Block(b) | ExprKind::Unsafe(b) => {
            if let Some(t) = b.tail.as_deref() {
                tail_exprs(t, out);
            }
        }
        ExprKind::If { then, els, .. } => {
            if let Some(t) = then.tail.as_deref() {
                tail_exprs(t, out);
            }
            if let Some(x) = els.as_deref() {
                tail_exprs(x, out);
            }
        }
        ExprKind::Match { arms, .. } => {
            for a in arms {
                tail_exprs(&a.body, out);
            }
        }
        _ => out.push(e),
    }
}

/// Whether the IR takes the program's own unions (`MIMIC_IR_UNIONS=0`:
/// not, to compare).
fn unions() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("MIMIC_IR_UNIONS").as_deref() != Ok("0"))
}

/// Whether a record kept in registers is put on the heap where its plain
/// record is wanted, one of another shape made elsewhere
/// (`MIMIC_IR_RECSHAPE=0`: not, to compare).
fn rec_shapes() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("MIMIC_IR_RECSHAPE").as_deref() != Ok("0"))
}

/// Whether `m[k] = v` on a map of the checker's type `map` can be an
/// [`Op::Put`]: a key of its key type, a whole number, a float or a text,
/// and a value of its value type, a number or a truth value.
/// The IR's type of the values of a map whose values are numbers or
/// truth values.
pub fn map_val_ty(map: mimic_check::types::Ty) -> Option<Ty> {
    let mimic_check::types::Ty::Map(id) = map else { return None };
    match mimic_check::types::map_kv(id).1 {
        mimic_check::types::Ty::I64 => Some(Ty::I64),
        mimic_check::types::Ty::F64 => Some(Ty::F64),
        mimic_check::types::Ty::Bool => Some(Ty::Bool),
        _ => None,
    }
}

pub fn map_put_ok(map: mimic_check::types::Ty, k: Ty, v: Ty) -> bool {
    use mimic_check::types::{El, Ty as C};
    let C::Map(id) = map else { return false };
    let (kt, vt) = mimic_check::types::map_kv(id);
    let key = match kt {
        C::I64 => k == Ty::I64,
        C::F64 => k == Ty::F64,
        C::Arr(El::Char, _) => matches!(k, Ty::List(C::Arr(El::Char, _))),
        _ => false,
    };
    key && match vt {
        C::I64 => v == Ty::I64,
        C::F64 => v == Ty::F64,
        C::Bool => v == Ty::Bool,
        _ => false,
    }
}

/// Whether `t` is the standard `Option[T]` or `Result[T, E]`, its value
/// `T` a number, a truth value, a list or a record (of a type the IR has).
pub fn option_or_result(p: &mimic_check::Program, t: mimic_check::types::Ty) -> bool {
    let mimic_check::types::Ty::Obj(id) = t else { return false };
    let td = &p.types[mimic_check::types::obj_tid(id)];
    if !matches!(td.decl.kind, mimic_syntax::ast::TypeKind::Union(_)) || !matches!(td.decl.name.as_str(), "Option" | "Result") {
        return false;
    }
    let args = mimic_check::types::obj_args(id);
    args.first().is_some_and(|a| matches!(Ty::of(p, *a), Some(Ty::I64 | Ty::F64 | Ty::Bool | Ty::Int(_) | Ty::F32 | Ty::Cplx(_) | Ty::List(_) | Ty::Rec(mimic_check::types::Ty::Obj(_) | mimic_check::types::Ty::Tup(_)))) && !option_or_result(p, *a))
}

/// The IR types of the parts of a tuple held on the heap: 2 to 4 numbers,
/// truth values, lists and records, one at least a list or a record (one of
/// numbers alone is kept in registers).
pub fn heap_tuple(p: &mimic_check::Program, t: mimic_check::types::Ty) -> Option<Vec<Ty>> {
    let mimic_check::types::Ty::Tup(id) = t else { return None };
    if parts(p, t).is_some() {
        return None;
    }
    let es = mimic_check::types::tuple_elems(id).into_iter().map(|c| Ty::of(p, c)).collect::<Option<Vec<_>>>()?;
    let ok = (2..=4).contains(&es.len())
        && es.iter().all(|t| matches!(t, Ty::I64 | Ty::F64 | Ty::Bool | Ty::Int(_) | Ty::F32 | Ty::Cplx(_) | Ty::List(_) | Ty::Rec(mimic_check::types::Ty::Obj(_))))
        && es.iter().any(|t| matches!(t, Ty::List(_) | Ty::Rec(_)));
    ok.then_some(es)
}

/// A short list's element type and length (1 … 16 numbers or truth values).
pub fn short_list(t: mimic_check::types::Ty) -> Option<(mimic_check::types::El, u32)> {
    use mimic_check::types::Ty as C;
    match t {
        C::Arr(el, n) if mimic_check::types::reg_el(el) && n > 0 && n as usize <= mimic_check::types::MAX_FIXED => Some((el, n)),
        _ => None,
    }
}

/// The parts of a value kept in registers, in order: a short list's
/// elements, a tuple's, a record's fields as declared. The same rule as the
/// code generator's: numbers, truth values and short lists, 64 numbers at
/// most. None for anything else.
pub fn parts(p: &mimic_check::Program, t: mimic_check::types::Ty) -> Option<Vec<mimic_check::types::Ty>> {
    use mimic_check::types::{self as ct, Ty as C};
    if let Some((el, n)) = short_list(t) {
        return Some(vec![C::of_el(el); n as usize]);
    }
    let ps: Vec<C> = match t {
        C::Tup(id) => ct::tuple_elems(id),
        C::Obj(id) => {
            let tid = ct::obj_tid(id);
            let mimic_syntax::ast::TypeKind::Record(fs) = &p.types[tid].decl.kind else { return None };
            fs.iter().map(|(_, ft, _)| ct::field_type(p, tid, t, ft)).collect()
        }
        _ => return None,
    };
    let mut n = 0usize;
    for x in &ps {
        match x {
            C::I64 | C::F64 | C::Bool => n += 1,
            _ => n += short_list(*x)?.1 as usize,
        }
    }
    (!ps.is_empty() && n <= 64).then_some(ps)
}

/// A value: the result of one instruction (or a function parameter).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Val(pub u32);

impl fmt::Display for Val {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "%{}", self.0)
    }
}

#[derive(Clone, Debug)]
pub enum Op {
    Int(i64),
    Float(f64),
    Bool(bool),
    Unit,
    /// No list or record yet (a null reference), owned: what a loop's state
    /// holds in the place of the value it returns until its `return` sets
    /// it (released as any owned value, which a null reference allows).
    Null,
    /// The function's parameter number `n`.
    Param(u32),
    /// The function's parameter number `n`, which it takes over: the caller
    /// handed over a reference, owned here (released after its last use, or
    /// moved on).
    Take(u32),
    /// An operator on two values, both always evaluated (`and`/`or` become
    /// an [`Op::If`]).
    Bin(BinOp, Val, Val),
    Un(UnOp, Val),
    /// A call of a user function. `site` is the call's syntax node (what
    /// the code generator keys the callee's specialisation and placement by).
    /// `takes`: which parameters the callee takes over; `moves`: which
    /// arguments are handed over as they are (an owned value at its last
    /// use, set by [`own`]), the others lent (a callee that takes one gets a
    /// reference of its own).
    /// `ctx`: 0 for a call in the function's own body, else 1 + the
    /// [`Function::inlined`] entry of the inlined body it is in (whose
    /// types the site is looked up in).
    /// `views`: empty, or for each of the callee's parameters whether it is
    /// handed a view of bytes ([`views`]): its version taking views is
    /// called, the parameter's argument the list the view reads, and after
    /// the arguments, for each view in order, its offset and its length.
    Call { site: usize, callee: mimic_check::FnId, args: Vec<Val>, takes: Vec<bool>, moves: Vec<bool>, ctx: u32, views: Vec<bool> },
    /// `if cond { then } else { els }`: the value the branch taken yields.
    If { cond: Val, then: Region, els: Region },
    /// A value kept in registers made of its parts (a tuple's elements, a
    /// short list's, a record's fields in declaration order).
    Make(Vec<Val>),
    /// Part `k` of a value kept in registers (of [`Ty::Parts`] too: a
    /// value on the heap borrowed).
    Get(Val, u32),
    /// Parts made one value of [`Ty::Parts`] (a loop's state, what a
    /// branch changes): owned, each value on the heap handed over where
    /// `moves` says (set by [`own`]), else with a reference of its own.
    Pack { parts: Vec<Val>, moves: Vec<bool> },
    /// The value with part `k` replaced (`{ r with f: x }`).
    Set(Val, u32, Val),
    /// Element `i` of a short list kept in registers (an index out of range
    /// stops the program, as for a list on the heap).
    GetAt(Val, Val),
    /// A short list kept in registers with element `i` replaced (`put`;
    /// checked as `GetAt`).
    SetAt(Val, Val, Val),
    /// The length of a list.
    Len(Val),
    /// A number given where another kind of number is declared (`let b:
    /// u8 = x & 255`, `let p: i64 = port`): converted, a narrower whole
    /// number checked (a value it cannot hold stops the program).
    Convert(Val),
    /// Another reference of its own to a list or record that lives on
    /// (retained; owned): what an `if`'s branch gives when it gives a value
    /// held outside it and still used after (placed by [`own`]).
    Share(Val),
    /// Part `k` of the parts a call gave ([`Ty::Parts`]): a value on the
    /// heap is owned (the call handed it over).
    Part(Val, u32),
    /// Element `i` of a list whose elements are of kind `el` (an index out
    /// of range stops the program). A record or a row on the heap is a
    /// reference of its own, unless borrowed (the last flag, set by the
    /// ownership pass as a field's is: the list lives until its last use).
    Index(Val, Val, mimic_check::types::El, bool),
    /// `+/ ×/ ⌈/ ⌊/` of the elements `tree` computes, of kind `el`, in one
    /// loop (no list in between). Of a list alone (a [`Tree::Leaf`]), `⌈/`
    /// and `⌊/` of an empty one stop the program, as the runtime's
    /// reductions do; of a computation they give the identity, as the old
    /// path's fused reductions do.
    Reduce(mimic_syntax::glyphs::Prim, Tree, mimic_check::types::El),
    /// The list of the elements `tree` computes, in one loop (owned).
    Map(Tree),
    /// Releases an owned list right after its last use in its region
    /// (placed by [`own`]; gives nothing).
    Drop(Val),
    /// A record of type `tid` on the heap, its fields in declaration order
    /// (owned). `moves`: the fields handed over as they are (owned values at
    /// their last use, set by [`own`]); the record takes a reference of its
    /// own to the others.
    /// `var`: a variant of a union of the program's own (`Push(x)`, `Add`),
    /// its fields as a record's.
    Record { tid: usize, var: Option<u32>, fields: Vec<Val>, moves: Vec<bool> },
    /// Field `k` of a record on the heap: borrowed from a borrowed record,
    /// its own reference from an owned one, unless `borrow` (set by
    /// [`own`]: the record is kept until the field's last use). `take` (set
    /// by [`own`]): the last read of the field from an owned record that a
    /// `with` writes it again in: taken out of the record (its slot left
    /// empty) when the record is held once, so the list it gives is held
    /// once too and changes in place.
    /// `var`: field `k` of that variant of a union of the program's own
    /// (the value known to be of it: a `match` arm's).
    Field { base: Val, tid: usize, var: Option<u32>, k: u32, borrow: bool, take: bool },
    /// Which variant (0, 1, …) a value of a union of the program's own is
    /// (borrowed).
    Tag(Val),
    /// `{ base with … }` of a record on the heap: fields `k` replaced
    /// (owned). It changes the record in place when it is held once:
    /// `moved` (set by [`own`]) hands it the base, an owned value at its
    /// last use; else the base is lent, and copied unless held once.
    /// `moves`: the new values handed over as they are, as [`Op::Record`]'s.
    /// `changes`: list fields changed from their own old value (`{ s with
    /// v: put(s.v, i, x) }`): taken out of the record once it is held once,
    /// changed in place when held once themselves, stored back.
    /// `var`: the base is that variant of a union of the program's own,
    /// built again with new fields (a `match` arm's `Bin(a, v, b) => Bin(…)`:
    /// the matched node, held once, takes them in place).
    With { base: Val, tid: usize, var: Option<u32>, fields: Vec<(u32, Val)>, moved: bool, moves: Vec<bool>, changes: Vec<(u32, Vec<Change>)> },
    /// Whether an `Option` or `Result` on the heap (borrowed) is `Some`
    /// or `Ok` (`let x = v else { … }`).
    IsOk(Val),
    /// Whether a text (borrowed) is this one, byte for byte: a `match` arm's
    /// text pattern (`"go" => …`).
    TextIs(Val, String),
    /// Whether a text (borrowed) matches a text pattern with captures
    /// (`"/users/{id: i64}" => …`), as the runtime's `mim_route` does.
    Route(Val, Vec<RoutePart>),
    /// The captures of a text pattern known to match the text (borrowed),
    /// found once: where each starts and ends, for [`Op::RouteCap`] (the
    /// value stands for them; it is read by nothing else).
    RouteSpans(Val, Vec<RoutePart>),
    /// Capture `k` of the text (borrowed) found by its [`Op::RouteSpans`]:
    /// a text of its own (owned), or an i64 or f64 (the pattern's type).
    RouteCap(Val, Val, u32),
    /// The value an `Option` or `Result` on the heap (borrowed) that is
    /// `Some` or `Ok` holds: a value of its own (owned when on the heap).
    Payload(Val),
    /// `put(list, index, value)` on a list of i64 or of bytes (owned; a
    /// value not a byte stops the program on bytes): in place when
    /// `moved` (set by [`own`]: the list at its last use) and held once,
    /// else on a copy; an index out of range stops the program.
    Put { list: Val, index: Val, value: Val, moved: bool },
    /// `push(list, value)` on a list of i64 or of bytes (owned), as
    /// [`Op::Put`] (a value not a byte makes bytes a list of i64, as the
    /// runtime's push does).
    Push { list: Val, value: Val, moved: bool },
    /// `concat(list, value)` on a list of i64 (owned) with another list
    /// of i64 (or a short list in registers, borrowed), as [`Op::Put`]:
    /// `if run > 0 { concat(s.out, run_byte(run)) } else { s.out }` appends
    /// to `s.out` in place where it is taken out of its record.
    Concat { list: Val, value: Val, moved: bool },
    /// `concat`s of lists of i64, of their takes and drops (`xs ↑ n`,
    /// `xs ↓ n`) and of numbers, as one new list (owned), made at its whole
    /// length with each piece copied in: no list made for a piece
    /// (`concat([x], concat(t ↑ r, t ↓ (r + 1)))`, `bwt`'s move to front).
    /// The lists are lent.
    Join(Vec<Piece>),
    /// An expression the IR does not cover yet (a map, a reduction, a call
    /// of the runtime, …), compiled by the code generator's old path where
    /// it stands: `uses` are the variables it reads, given as these IR
    /// values. A bridge while the IR grows; each kind becomes an operation
    /// of its own. (The syntax node lives as long as the compile.)
    /// `lazies`: `let`s of lists used only inside array expressions, never
    /// built: the old path fuses each into where it is read (in order:
    /// one may read an earlier one). `moves[k]`: the expression is the last
    /// use of `uses[k]`, a record or a list (not text), which the old path
    /// may move on there (into a loop that changes it in place, a `push`
    /// that grows it in place) or release after it.
    /// `ctx`: the body it is in, as [`Op::Call`]'s.
    /// `fork`: the calls of a run of independent `let`s (this expression
    /// the first) the old path starts here in parallel, each later one's
    /// embedding taking its result ([`Hints::fork_run`]); `uses` then holds
    /// what they all read.
    Embed { expr: *const mimic_syntax::ast::Expr, uses: Vec<(String, Val, Ty)>, lazies: Vec<(String, *const mimic_syntax::ast::Expr)>, moves: Vec<bool>, ctx: u32, fork: Vec<*const mimic_syntax::ast::Expr> },
    /// `name[k] = expr` on a map whose values are numbers or truth values,
    /// `expr` reading `name[k]` only at `cells` (expression ids: `name[k]`,
    /// or `if has(name, k) { name[k] } else { d }`, `default` then `d`) and
    /// otherwise the variables `uses` (numbers, borrowed): the map with k's
    /// value computed where it is kept, k looked up once (added with
    /// `default` where missing; without one a missing key stops the
    /// program). `map` owned and changed in place when `moved` (set by
    /// [`own`]) and held once, else a copy is. The expression is compiled
    /// by the old path, as [`Op::Embed`]'s is.
    MapCell { map: Val, name: String, key: Val, default: Option<Val>, expr: *const mimic_syntax::ast::Expr, uses: Vec<(String, Val, Ty)>, cells: Vec<usize>, moved: bool },
    /// `has(map, key)` where the branch it decides reads `map[key]`: the
    /// entry holding `key` (a number ≥ 0), or -1 when it is missing. `of`
    /// is the map's type (keys numbers or texts, values numbers or truth
    /// values); the map and the key are borrowed.
    MapFind { map: Val, key: Val, of: mimic_check::types::Ty },
    /// The value of the entry `entry` of `map` (borrowed) that
    /// [`Op::MapFind`] found there, the map unchanged since: `map[key]`
    /// read without looking the key up again.
    MapAt { map: Val, entry: Val, of: mimic_check::types::Ty },
    /// A loop over a state (`x ▷ evolve(n, s => …)`, `x ▷ settle(s => …,
    /// s => …)`): `var` is the state, defined by the loop and seen by its
    /// regions; it starts as `init`; `step` yields the next state. With
    /// `count` (evolve) the step runs that many times (a negative count
    /// stops the program); with `done` (settle) it runs until `done`,
    /// asked before each step, yields true. The loop gives the last state.
    /// A state on the heap (a list, a record) is owned by the loop: `step`
    /// is given it (takes it on or releases it) and yields the next one,
    /// owned; `done` borrows it. `moved`: `init` handed over as it is (its
    /// last use), else the loop holds a reference of its own.
    /// `extra`: a loop made of a function calling itself last (a heap's
    /// sift, inlined in a step): the record state carries these numbers as
    /// fields after its own (the function's other parameters, and a truth
    /// value first: the call that returns instead of calling itself sets
    /// it), read and written as fields `n`, `n + 1`, … of the record. Only
    /// a loop kept in registers has them ([`tail_loops_ok`]).
    /// `index` (with `count` only): a value the loop defines, seen by the
    /// step, the number of steps run before this one (0 ‥ count - 1): a
    /// `for i in a ‥ b` loop's counter, `a` added to it.
    Loop { init: Val, var: Val, count: Option<Val>, index: Option<Val>, done: Option<Region>, step: Region, moved: bool, extra: Vec<Val> },
    /// Stops the program with this message when the truth value is true
    /// (gives nothing): `⍳ n` of a negative `n` where a loop counts to it.
    Check(Val, &'static str),
}

/// One change of a list of i64 (in a [`Op::With`]'s `changes`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Change {
    Put(Val, Val),
    Push(Val),
    /// `concat(field, ys)`: `ys` a list of i64, on the heap or in registers.
    Concat(Val),
    /// `concat(field, x ⥊ [n])`: `n` copies of the number `x` (a negative
    /// `n` stops the program, as `⥊` does).
    Fill(Val, Val),
    /// `concat(field, ys)` of a short list of i64 whose length is known
    /// only when running (`if run > 0 { [192 | run - 1] } else { [] }`):
    /// a value kept in registers, its length then its numbers (as many as
    /// the longest it can be), the first length of them appended.
    Short(Val),
}

impl Change {
    fn any_val(&self, p: &mut dyn FnMut(Val) -> bool) -> bool {
        match self {
            Change::Put(i, x) | Change::Fill(i, x) => p(*i) || p(*x),
            Change::Push(x) | Change::Concat(x) | Change::Short(x) => p(*x),
        }
    }

    fn vals(&self) -> Vec<Val> {
        match self {
            Change::Put(i, x) | Change::Fill(i, x) => vec![*i, *x],
            Change::Push(x) | Change::Concat(x) | Change::Short(x) => vec![*x],
        }
    }
}

/// A computation over lists done one element at a time: every list in it
/// is read at the same index (all of one length, or the program stops),
/// and no list is built in between. The fused engine compiles it (SIMD,
/// split over the cores when large).
#[derive(Clone, Debug)]
pub enum Tree {
    /// Element `i` of a list the IR holds, of kind `el`.
    Leaf(Val, mimic_check::types::El),
    /// A number the IR holds, the same for every element.
    Scalar(Val),
    /// A number written in the program.
    Int(i64),
    Float(f64),
    /// `⍳ n`: the index itself (`n` the length).
    Iota(Val),
    Bin(BinOp, Box<Tree>, Box<Tree>),
    Un(UnOp, Box<Tree>),
    /// The value made one of a sized type (`f32`, `u16`, …: rounded or
    /// wrapped), as an operation on that type gives it: its operands, and
    /// its result where the result is of that type (the code generator's
    /// fuse.rs `Node::Narrow`).
    Narrow(mimic_check::types::El, Box<Tree>),
    /// A list the old path's engine computes element by element (`xs ¨ f`),
    /// built inside the loop from its syntax: `uses` the variables it reads,
    /// `lazies` the lazy lets (as for [`Op::Embed`]).
    /// `ctx`: the body it is in, as [`Op::Embed`]'s (a small helper's
    /// body inlined: `nbody`'s `pulls`).
    Ast { expr: *const mimic_syntax::ast::Expr, uses: Vec<(String, Val, Ty)>, lazies: Vec<(String, *const mimic_syntax::ast::Expr)>, ctx: u32 },
}

impl Tree {
    /// Whether `p` holds of a value it reads ([`Tree::vals`]' order).
    pub fn any_val(&self, p: &mut dyn FnMut(Val) -> bool) -> bool {
        match self {
            Tree::Leaf(v, _) | Tree::Scalar(v) | Tree::Iota(v) => p(*v),
            Tree::Int(_) | Tree::Float(_) => false,
            Tree::Bin(_, a, b) => a.any_val(p) || b.any_val(p),
            Tree::Un(_, a) | Tree::Narrow(_, a) => a.any_val(p),
            Tree::Ast { uses, .. } => uses.iter().any(|(_, v, _)| p(*v)),
        }
    }

    /// The IR values it reads.
    pub fn vals(&self, out: &mut Vec<Val>) {
        match self {
            Tree::Leaf(v, _) | Tree::Scalar(v) | Tree::Iota(v) => out.push(*v),
            Tree::Int(_) | Tree::Float(_) => {}
            Tree::Bin(_, a, b) => {
                a.vals(out);
                b.vals(out);
            }
            Tree::Un(_, a) | Tree::Narrow(_, a) => a.vals(out),
            Tree::Ast { uses, .. } => out.extend(uses.iter().map(|(_, v, _)| *v)),
        }
    }

    pub fn reads(&self, v: Val) -> bool {
        self.any_val(&mut |x| x == v)
    }

    fn show(&self) -> String {
        match self {
            Tree::Leaf(v, _) => format!("{v}[i]"),
            Tree::Scalar(v) => v.to_string(),
            Tree::Int(n) => n.to_string(),
            Tree::Float(x) => format!("{x:?}"),
            Tree::Iota(n) => format!("⍳{n}"),
            Tree::Bin(op, a, b) => format!("({} {} {})", a.show(), op.symbol(), b.show()),
            Tree::Un(op, a) => format!("{op:?}({})", a.show()),
            Tree::Narrow(el, a) => format!("{el:?}({})", a.show()),
            Tree::Ast { uses, lazies, .. } => {
                let mut a: Vec<String> = uses.iter().map(|(n, v, _)| format!("{n}={v}")).collect();
                a.extend(lazies.iter().map(|(n, _)| format!("{n}=lazy")));
                format!("ast({})", a.join(", "))
            }
        }
    }
}

#[derive(Clone, Debug)]
pub struct Inst {
    pub dst: Val,
    pub ty: Ty,
    pub op: Op,
    /// Where it comes from in the source (for debug information).
    pub span: mimic_syntax::Span,
}

/// A list of instructions and the value it yields.
#[derive(Clone, Debug, Default)]
pub struct Region {
    pub insts: Vec<Inst>,
    pub result: Option<Val>,
}

#[derive(Clone, Debug)]
pub struct Function {
    pub name: String,
    pub params: Vec<(String, Ty)>,
    pub ret: Ty,
    pub body: Region,
    /// How many values the function defines (parameters included).
    pub values: u32,
    /// The functions whose bodies are lowered in place in this one (a
    /// loop's step), each as specialised there: the types a call or an
    /// embedding inside such a body is compiled with (see [`Op::Call`]).
    pub inlined: Vec<(mimic_check::FnId, std::rc::Rc<mimic_check::types::Spec>)>,
    /// The lists made here that live on the function's stack (see
    /// [`escape`]): each map's value, with the most elements its stack
    /// block holds (a longer list is made on the heap, as any other).
    pub stack: Vec<(Val, u64)>,
    /// The list of numbers the function makes and gives back, read by
    /// nothing else (see [`escape`]), with the elements a block its caller
    /// provides holds: a caller keeping the result in its function makes it
    /// there (a longer one on the heap, as any other).
    pub ret_block: Option<(Val, u64)>,
}

/// A piece of an [`Op::Join`].
#[derive(Clone, Debug)]
pub enum Piece {
    /// a whole list of i64 (on the heap)
    Whole(Val),
    /// `list ↑ n`: its first n numbers (its last -n when n < 0; all of
    /// them when it is shorter)
    Take(Val, Val),
    /// `list ↓ n`: all but its first n (its last -n when n < 0)
    Drop(Val, Val),
    /// one number
    Num(Val),
    /// a map's elements written straight into their place in the joined
    /// list, no list of their own made (its length the length of the
    /// lists it reads): a map read only by this join, moved into it
    /// ([`fuse`])
    Map(Tree),
    /// `n` bytes of a list of bytes from `at` (in it: checked before), a
    /// view of bytes made a list of its own ([`views`])
    Part(Val, Val, Val),
    /// a whole list handed over at its last use ([`own`]): the join made
    /// in that list's own block, its elements moved up into their place,
    /// when nothing else holds it and the block has room (a header put in
    /// front of a body of megabytes built in a loop, no second block made
    /// and filled); else copied as a whole list is, and let go
    Own(Val),
}

impl Piece {
    /// Whether `p` holds of a value it reads ([`Piece::vals`]' order).
    pub fn any_val(&self, p: &mut dyn FnMut(Val) -> bool) -> bool {
        match self {
            Piece::Whole(v) | Piece::Num(v) | Piece::Own(v) => p(*v),
            Piece::Take(l, n) | Piece::Drop(l, n) => p(*l) || p(*n),
            Piece::Part(l, at, n) => p(*l) || p(*at) || p(*n),
            Piece::Map(t) => t.any_val(p),
        }
    }

    pub fn vals(&self) -> Vec<Val> {
        match self {
            Piece::Whole(v) | Piece::Num(v) | Piece::Own(v) => vec![*v],
            Piece::Take(l, n) | Piece::Drop(l, n) => vec![*l, *n],
            Piece::Part(l, at, n) => vec![*l, *at, *n],
            Piece::Map(t) => {
                let mut out = Vec::new();
                t.vals(&mut out);
                out
            }
        }
    }
}

impl Op {
    /// The values the operation reads itself (not inside its regions).
    pub fn operands(&self) -> Vec<Val> {
        let mut out = Vec::new();
        self.each_operand(&mut |v| out.push(v));
        out
    }

    /// [`Op::operands`] one at a time, in the same order, no list made.
    pub fn each_operand(&self, f: &mut dyn FnMut(Val)) {
        self.any_operand(&mut |v| {
            f(v);
            false
        });
    }

    /// Whether `p` holds of an operand ([`Op::operands`]' order), stopping
    /// at the first that does; no list made.
    pub fn any_operand(&self, p: &mut dyn FnMut(Val) -> bool) -> bool {
        match self {
            Op::Int(_) | Op::Float(_) | Op::Bool(_) | Op::Unit | Op::Null | Op::Param(_) | Op::Take(_) => false,
            Op::Bin(_, a, b) | Op::Index(a, b, _, _) | Op::Set(a, _, b) | Op::GetAt(a, b) | Op::MapFind { map: a, key: b, .. } | Op::MapAt { map: a, entry: b, .. } | Op::RouteCap(a, b, _) => p(*a) || p(*b),
            Op::SetAt(a, b, c) => p(*a) || p(*b) || p(*c),
            Op::Un(_, a) | Op::Convert(a) | Op::Get(a, _) | Op::Part(a, _) | Op::Share(a) | Op::Len(a) | Op::Drop(a) | Op::Field { base: a, .. } | Op::Tag(a) | Op::IsOk(a) | Op::TextIs(a, _) | Op::Route(a, _) | Op::RouteSpans(a, _) | Op::Payload(a) | Op::Check(a, _) | Op::If { cond: a, .. } => p(*a),
            Op::Record { fields: xs, .. } | Op::Call { args: xs, .. } | Op::Make(xs) | Op::Pack { parts: xs, .. } => xs.iter().any(|v| p(*v)),
            Op::With { base, fields, changes, .. } => p(*base) || fields.iter().any(|f| p(f.1)) || changes.iter().any(|(_, cs)| cs.iter().any(|c| c.any_val(p))),
            Op::Put { list, index, value, .. } => p(*list) || p(*index) || p(*value),
            Op::Push { list, value, .. } | Op::Concat { list, value, .. } => p(*list) || p(*value),
            Op::Join(ps) => ps.iter().any(|x| x.any_val(p)),
            Op::Reduce(_, t, _) | Op::Map(t) => t.any_val(p),
            Op::Embed { uses, .. } => uses.iter().any(|(_, v, _)| p(*v)),
            Op::MapCell { map, key, default, uses, .. } => p(*map) || p(*key) || matches!(default, Some(d) if p(*d)) || uses.iter().any(|(_, v, _)| p(*v)),
            Op::Loop { init, count, extra, .. } => p(*init) || matches!(count, Some(c) if p(*c)) || extra.iter().any(|v| p(*v)),
        }
    }

    /// Whether the operation reads `v` itself (not inside its regions).
    pub fn reads(&self, v: Val) -> bool {
        self.any_operand(&mut |x| x == v)
    }

    /// Whether the operation reads `v`, itself or anywhere in its regions.
    pub fn mentions(&self, v: Val) -> bool {
        self.reads(v) || self.any_region(&mut |g| g.mentions(v))
    }

    /// Whether `p` holds of a region inside the operation ([`Op::regions`]'
    /// order), no list made.
    pub fn any_region(&self, p: &mut dyn FnMut(&Region) -> bool) -> bool {
        match self {
            Op::If { then, els, .. } => p(then) || p(els),
            Op::Loop { done, step, .. } => matches!(done, Some(d) if p(d)) || p(step),
            _ => false,
        }
    }

    /// The regions inside the operation.
    pub fn regions(&self) -> Vec<&Region> {
        match self {
            Op::If { then, els, .. } => vec![then, els],
            Op::Loop { done, step, .. } => done.iter().chain(std::iter::once(step)).collect(),
            _ => vec![],
        }
    }
}

impl Region {
    /// Whether anything in the region (its regions included) reads `v`.
    pub fn mentions(&self, v: Val) -> bool {
        self.result == Some(v) || self.insts.iter().any(|i| i.op.mentions(v))
    }
}

/// `xs[i] = put(xs[i], j, x)` (or `push(xs[i], x)`, `concat(xs[i], ys)`)
/// of a list of lists of i64, after [`own`]: the pairs (the row's change,
/// the put of its result back into the list) where the row can be taken
/// out of the list and changed in place. The list is handed to the put back
/// (its last use: nothing reads it, or a row borrowed from it, after); the
/// row is read from it at the same index, borrowed, for that change alone;
/// the changed row goes back there alone; between the change and the put
/// back only drops of other values run. Without this the change copied the
/// row every time (a change of a borrowed list makes a new one), and the
/// put back took a reference of its own to the copy: a grid's two cells
/// traded, or an adjacency list grown by `adj[u] = push(adj[u], v)`, copied
/// a whole row per change.
pub fn row_changes(r: &Region) -> Vec<(Val, Val)> {
    use mimic_check::types::{El, Ty as C};
    fn count(r: &Region, v: Val) -> usize {
        let mut n = (r.result == Some(v)) as usize;
        for i in &r.insts {
            n += i.op.operands().iter().filter(|o| **o == v).count();
            n += i.op.regions().iter().map(|g| count(g, v)).sum::<usize>();
        }
        n
    }
    let int_row = |t: Ty| matches!(t, Ty::List(C::Arr(El::I64, _)));
    let def = |v: Val| r.insts.iter().position(|i| i.dst == v);
    let mut out = Vec::new();
    for (k, d) in r.insts.iter().enumerate() {
        let Op::Put { list: h, index: at, value: b, moved: true } = d.op else { continue };
        if !matches!(d.ty, Ty::List(C::Arr(El::Rows(_), 0))) {
            continue;
        }
        let Some(kb) = def(b).filter(|&kb| kb < k) else { continue };
        let bi = &r.insts[kb];
        // (a concat of numbers in registers only: a list on the heap could
        // be the row itself, read while it changes)
        let a = match bi.op {
            Op::Put { list, moved: false, .. } | Op::Push { list, moved: false, .. } if int_row(bi.ty) => list,
            Op::Concat { list, value, moved: false } if int_row(bi.ty) && def(value).is_some_and(|kv| matches!(r.insts[kv].ty, Ty::Agg(_))) => list,
            _ => continue,
        };
        let read = def(a).is_some_and(|ka| ka < kb && matches!(r.insts[ka].op, Op::Index(l, i, El::Rows(_), true) if l == h && i == at) && int_row(r.insts[ka].ty));
        // (the row read for the change alone; the change put back alone,
        // its drop after the put back the only other use)
        let drops = r.insts[k + 1..].iter().filter(|i| matches!(i.op, Op::Drop(x) if x == b)).count();
        let between = r.insts[kb + 1..k].iter().all(|i| matches!(i.op, Op::Drop(x) if x != h && x != a && x != b));
        if read && between && drops <= 1 && count(r, a) == 1 && count(r, b) == 1 + drops {
            out.push((b, d.dst));
        }
    }
    out
}

/// Whether a loop over a list of i64 (`var`) may keep the list's length
/// and room in registers from step to step: the list is only measured and
/// read (`len`, an element) and changed by `push`/`put` handed it at its
/// last use, each change's list the next one's, the last the state the step
/// yields; nothing else sees it (no call, no branch, no record), so nothing
/// takes another reference to it and it stays held once by the loop.
pub fn list_in_registers(var: Val, var_ty: Ty, done: Option<&Region>, step: &Region) -> bool {
    // (of i64, or of bytes the code generator proved: kept so too)
    if !matches!(var_ty, Ty::List(mimic_check::types::Ty::Arr(mimic_check::types::El::I64 | mimic_check::types::El::U8, 0))) {
        return false;
    }
    // a region in which `cur` (the list) is only read
    let reads_only = |r: &Region, cur: Val| {
        r.result != Some(cur)
            && r.insts.iter().all(|i| match &i.op {
                Op::Len(_) => true,
                Op::Index(_, k, _, _) => *k != cur,
                op => !op.mentions(cur),
            })
    };
    if let Some(d) = done
        && !reads_only(d, var)
    {
        return false;
    }
    let mut cur = var;
    for i in &step.insts {
        match &i.op {
            Op::Len(_) => {}
            Op::Index(_, k, _, _) if *k != cur => {}
            Op::Push { list, value, moved: true } if *list == cur && *value != cur => cur = i.dst,
            Op::Put { list, index, value, moved: true } if *list == cur && *index != cur && *value != cur => cur = i.dst,
            Op::Concat { list, value, moved: true } if *list == cur && *value != cur => cur = i.dst,
            // a loop of its own over the list, kept in registers too (an
            // inner flatten appending onto it: see `append`): handed the
            // registers, it gives them back
            Op::Loop { init, var: v2, count: Some(c), done: None, step: s2, moved: true, extra, .. } if *init == cur && *c != cur && extra.is_empty() && !s2.mentions(cur) && list_in_registers(*v2, i.ty, None, s2) => cur = i.dst,
            op => {
                if op.mentions(cur) {
                    return false;
                }
            }
        }
    }
    cur != var && step.result == Some(cur)
}

/// How many numbers a step of a loop keeping its list in registers
/// ([`list_in_registers`]) adds to it: its pushes, when it only pushes and
/// puts (a concat or a loop of its own adds a number not known here).
pub fn loop_growth(var: Val, step: &Region) -> Option<u64> {
    let mut cur = var;
    let mut n = 0;
    for i in &step.insts {
        match &i.op {
            Op::Push { list, .. } if *list == cur => n += 1,
            Op::Put { list, .. } if *list == cur => {}
            Op::Concat { list, .. } if *list == cur => return None,
            Op::Loop { init, .. } if *init == cur => return None,
            _ => continue,
        }
        cur = i.dst;
    }
    Some(n)
}

/// A loop whose state is a list of f64 (`var`) changed only by `put` and
/// `push` handed over, and otherwise only read, in its step (as
/// [`list_in_registers`] asks of a list of i64, without its concats and
/// loops), and only read in `done`: `var` and its changes, which the loop
/// alone holds as it runs once the list is made held once when it starts.
pub fn list_held_chain(var: Val, done: Option<&Region>, step: &Region) -> Option<Vec<Val>> {
    let reads_only = |r: &Region, cur: Val| {
        r.result != Some(cur)
            && r.insts.iter().all(|i| match &i.op {
                Op::Len(_) => true,
                Op::Index(_, k, _, _) => *k != cur,
                op => !op.mentions(cur),
            })
    };
    if done.is_some_and(|d| !reads_only(d, var)) {
        return None;
    }
    let mut chain = vec![var];
    let mut cur = var;
    for i in &step.insts {
        match &i.op {
            Op::Len(_) => {}
            Op::Index(_, k, _, _) if *k != cur => {}
            Op::Push { list, value, moved: true } if *list == cur && *value != cur => cur = i.dst,
            Op::Put { list, index, value, moved: true } if *list == cur && *index != cur && *value != cur => cur = i.dst,
            op => {
                if chain.iter().any(|c| op.operands().contains(c) || op.regions().iter().any(|r| r.mentions(*c))) {
                    return None;
                }
                continue;
            }
        }
        if cur != *chain.last()? {
            chain.push(cur);
        }
    }
    (cur != var && step.result == Some(cur)).then_some(chain)
}

/// The lists of i64 or f64 in a loop's state of parts (`var`, of type `Ty::Parts`
/// whose parts are `parts`) that only the loop holds as it runs: in its
/// step, part `k` taken, then only read (`xs[i]`, `≢ xs`) or changed by
/// `put`/`push` handed over (each a change of the last), the last change
/// part `k` of the next state, made last; in `done`, only read. Made held
/// once when the loop starts, nothing can share them while it runs, so
/// their changes need not ask: each such part and its values in the step.
pub fn parts_held_lists(var: Val, parts: &[mimic_check::types::Ty], done: Option<&Region>, step: &Region) -> Vec<(u32, Vec<Val>)> {
    use mimic_check::types::{El, Ty as T};
    // (`v` only read in `r`, a value `r` may also hand on)
    fn only_read(r: &Region, v: Val) -> bool {
        r.result != Some(v)
            && r.insts.iter().all(|i| match &i.op {
                Op::Len(_) => true,
                Op::Index(_, k, _, _) => *k != v,
                op => !op.mentions(v),
            })
    }
    let Some(Inst { op: Op::Pack { .. }, .. }) = step.result.and_then(|r| step.insts.last().filter(|i| i.dst == r)) else { return Vec::new() };
    let mut out = Vec::new();
    for (k, t) in parts.iter().enumerate() {
        if *t != T::Arr(El::I64, 0) && *t != T::Arr(El::F64, 0) {
            continue;
        }
        let k = k as u32;
        // (`done` reads the state through its parts)
        if let Some(d) = done {
            let mut ok = true;
            for i in &d.insts {
                if let Op::Get(v, kk) = i.op
                    && v == var
                    && kk == k
                    && !only_read(d, i.dst)
                {
                    ok = false;
                }
            }
            if !ok || d.result == Some(var) {
                continue;
            }
        }
        let mut chain: Vec<Val> = Vec::new();
        let mut ok = true;
        let n = step.insts.len();
        for (at, i) in step.insts.iter().enumerate() {
            let cur = chain.last().copied();
            match &i.op {
                Op::Part(v, kk) if *v == var && *kk == k && cur.is_none() => chain.push(i.dst),
                // (the state's other parts)
                Op::Part(v, kk) | Op::Get(v, kk) if *v == var && *kk != k => {}
                Op::Len(_) => {}
                Op::Index(_, x, _, _) if Some(*x) != cur => {}
                Op::Put { list, index, value, moved: true } if Some(*list) == cur && Some(*index) != cur && Some(*value) != cur => chain.push(i.dst),
                Op::Push { list, value, moved: true } if Some(*list) == cur && Some(*value) != cur => chain.push(i.dst),
                // the next state, last: the list part `k` of it, alone
                Op::Pack { parts: ps, .. } if at + 1 == n => {
                    if cur.is_none() || ps.get(k as usize) != cur.as_ref() || ps.iter().filter(|x| Some(**x) == cur).count() != 1 {
                        ok = false;
                    }
                }
                op => {
                    // (the state itself, read anew; or a value of the chain
                    // used another way)
                    let used = |x: Val| op.mentions(x);
                    if used(var) || chain.iter().any(|c| used(*c)) {
                        ok = false;
                    }
                }
            }
            if !ok {
                break;
            }
        }
        if ok && !chain.is_empty() {
            out.push((k, chain));
        }
    }
    out
}

/// Whether a loop over a record (`var`) may keep the record's fields as
/// loop variables of their own: its regions only read its fields (a list
/// field only measured and read, `len` and an element), and the step makes
/// the next state from it by `with`s handed it at its last use (a list
/// field replaced, or changed by `push`, `put`, `concat`), through `if`s
/// whose branches each do so, the last the state it yields. Nothing else
/// sees the record (no call, no embedding, no other reference), so the
/// code generator can take it apart before the loop and put it back after.
pub fn record_in_registers(var: Val, var_ty: Ty, done: Option<&Region>, step: &Region) -> bool {
    if !matches!(var_ty, Ty::Rec(_)) {
        return false;
    }
    let list = Ty::List(mimic_check::types::Ty::Arr(mimic_check::types::El::I64, 0));
    // the lists read off the record: used only by `len`, an element, a
    // drop (the record keeps them)
    fn reads_only(r: &Region, l: Val) -> bool {
        r.result != Some(l)
            && r.insts.iter().all(|i| match &i.op {
                Op::Len(_) | Op::Drop(_) => true,
                Op::Index(_, k, _, _) => *k != l,
                op => !op.reads(l) && op.regions().iter().all(|r| reads_only(r, l)),
            })
    }
    // `r` given the record as `cur`: what it yields, the record made from
    // it (None: not of this shape). `whole`: the region the field reads
    // are checked in (the step's own, or the done region).
    fn walk(r: &Region, mut cur: Val, list: Ty, whole: &Region, may_change: bool) -> Option<Val> {
        for i in &r.insts {
            match &i.op {
                Op::Field { base, borrow, .. } if *base == cur => {
                    // (a list of i64, or of bytes: the code generator keeps
                    // either in registers)
                    if i.ty == list || i.ty == Ty::List(mimic_check::types::Ty::Arr(mimic_check::types::El::U8, 0)) {
                        // (in the step, borrowed: read before the record
                        // is changed, which may change the list in place)
                        if (may_change && !*borrow) || !reads_only(whole, i.dst) {
                            return None;
                        }
                    } else if !matches!(i.ty, Ty::I64 | Ty::F64 | Ty::Bool | Ty::Int(_) | Ty::F32 | Ty::Cplx(_)) {
                        return None;
                    }
                }
                Op::With { base, moved: true, fields, .. } if *base == cur && may_change => {
                    if fields.iter().any(|(_, v)| *v == cur) {
                        return None;
                    }
                    cur = i.dst;
                }
                // an expression left to the old path that reads the record
                // and gives a number or a list of i64: the record is put
                // together for it (and its lists checked after)
                Op::Embed { uses, moves, .. } if uses.iter().any(|u| u.1 == cur) && (matches!(i.ty, Ty::I64 | Ty::F64 | Ty::Bool | Ty::Int(_) | Ty::F32 | Ty::Cplx(_)) || i.ty == list) => {
                    if uses.iter().zip(moves).any(|(u, m)| u.1 == cur && *m) {
                        return None;
                    }
                }
                // a function calling itself last, inlined as a loop over
                // the record (with numbers of its own, see Op::Loop's
                // `extra`): its fields stay in registers through it too
                Op::Loop { init, var, count: None, done: Some(d), step: st, extra, .. } if *init == cur && may_change && !extra.is_empty() => {
                    if walk(d, *var, list, d, false) != Some(*var) || d.result == Some(*var) {
                        return None;
                    }
                    let c = walk(st, *var, list, st, true)?;
                    if c == *var || st.result != Some(c) {
                        return None;
                    }
                    cur = i.dst;
                }
                // an `if` giving a number that only reads the record (`l <
                // s.size and s.heap[l] < s.heap[k]`)
                Op::If { cond, then, els } if *cond != cur && !matches!(i.ty, Ty::Rec(_)) && then.result != Some(cur) && els.result != Some(cur) => {
                    if walk(then, cur, list, whole, may_change)? != cur || walk(els, cur, list, whole, may_change)? != cur {
                        return None;
                    }
                }
                Op::If { cond, then, els } if *cond != cur && (then.mentions(cur) || els.mentions(cur)) && may_change => {
                    let a = walk(then, cur, list, whole, true)?;
                    let b = walk(els, cur, list, whole, true)?;
                    // (a branch may give the record back as it was: `if v < 0
                    // { s } else { … }`)
                    if then.result != Some(a) || els.result != Some(b) {
                        return None;
                    }
                    cur = i.dst;
                }
                op => {
                    if op.mentions(cur) {
                        return None;
                    }
                }
            }
        }
        Some(cur)
    }
    if let Some(d) = done
        && (walk(d, var, list, d, false) != Some(var) || d.result == Some(var))
    {
        return false;
    }
    walk(step, var, list, step, true).is_some_and(|c| c != var && step.result == Some(c))
}

/// Whether every loop of `f` carrying numbers of its own (a function
/// calling itself, inlined: Op::Loop's `extra`) keeps its record in
/// registers: as a loop of its own, or inside a loop over that record that
/// does. `reg`: whether a record of that type can be (the target, its
/// fields).
pub fn tail_loops_ok(f: &Function, reg: &mut dyn FnMut(usize) -> bool) -> bool {
    fn go(r: &Region, inside: bool, reg: &mut dyn FnMut(usize) -> bool) -> bool {
        r.insts.iter().all(|i| match &i.op {
            Op::Loop { var, done, step, extra, .. } => {
                let regs = matches!(i.ty, Ty::Rec(mimic_check::types::Ty::Obj(t)) if reg(mimic_check::types::obj_tid(t))) && reg_loops().1 && record_in_registers(*var, i.ty, done.as_ref(), step);
                // (numbers carried: where this loop's record, or the one
                // around it, is kept in registers)
                (extra.is_empty() || inside || regs) && done.as_ref().is_none_or(|d| go(d, inside || regs, reg)) && go(step, inside || regs, reg)
            }
            op => op.regions().into_iter().all(|g| go(g, inside, reg)),
        })
    }
    go(&f.body, false, reg)
}

/// Whether the instruction gives a value on the heap it owns (a list or a
/// record): a call's, an `if`'s (both branches then yield owned values), a
/// record made or changed, a parameter taken over, …
pub fn owns(i: &Inst) -> bool {
    matches!(i.ty, Ty::List(_) | Ty::Rec(_)) && matches!(i.op, Op::Call { .. } | Op::If { .. } | Op::Null | Op::Embed { .. } | Op::MapCell { .. } | Op::Map(_) | Op::Record { .. } | Op::Field { borrow: false, .. } | Op::With { .. } | Op::Take(_) | Op::Put { .. } | Op::Push { .. } | Op::Concat { .. } | Op::Join(_) | Op::Loop { .. } | Op::Part(..) | Op::Share(_) | Op::Payload(_) | Op::RouteCap(..) | Op::Index(_, _, _, false))
}

/// A text pattern with captures as written (`/users/{id: i64}`).
pub fn route_text(parts: &[RoutePart]) -> String {
    parts
        .iter()
        .map(|p| match p {
            RoutePart::Text(t) => t.clone(),
            RoutePart::Capture { name, ty: Some(t) } => format!("{{{name}: {t}}}"),
            RoutePart::Capture { name, ty: None } => format!("{{{name}}}"),
        })
        .collect()
}

// ---- printing ---------------------------------------------------------------

impl fmt::Display for Function {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let ps: Vec<String> = self.params.iter().enumerate().map(|(i, (n, t))| format!("%{i} {n}: {}", t.name())).collect();
        writeln!(f, "fn {}({}) -> {} {{", self.name, ps.join(", "), self.ret.name())?;
        let mut s = String::new();
        region(&mut s, &self.body, 1);
        f.write_str(&s)?;
        for (v, n) in &self.stack {
            writeln!(f, "    // {v} on the stack (up to {n} elements)")?;
        }
        writeln!(f, "}}")
    }
}

fn region(out: &mut String, r: &Region, depth: usize) {
    let pad = "    ".repeat(depth);
    for i in &r.insts {
        let _ = write!(out, "{pad}{} = ", i.dst);
        match &i.op {
            Op::Int(n) => {
                let _ = writeln!(out, "{n}: i64");
            }
            Op::Float(x) => {
                let _ = writeln!(out, "{x:?}: f64");
            }
            Op::IsOk(v) => {
                let _ = writeln!(out, "is_ok {v}: bool");
            }
            Op::MapFind { map, key, .. } => {
                let _ = writeln!(out, "find {map}[{key}]: i64");
            }
            Op::MapAt { map, entry, .. } => {
                let _ = writeln!(out, "{map} entry {entry}: {}", i.ty.name());
            }
            Op::TextIs(v, t) => {
                let _ = writeln!(out, "{v} is {t:?}: bool");
            }
            Op::Route(v, parts) => {
                let _ = writeln!(out, "{v} is {:?}: bool", route_text(parts));
            }
            Op::RouteSpans(v, parts) => {
                let _ = writeln!(out, "{v} captures of {:?}", route_text(parts));
            }
            Op::RouteCap(v, at, k) => {
                let _ = writeln!(out, "{v} capture {k} at {at}: {}", i.ty.name());
            }
            Op::Tag(v) => {
                let _ = writeln!(out, "tag {v}: i64");
            }
            Op::Payload(v) => {
                let _ = writeln!(out, "payload {v}: {}", i.ty.name());
            }
            Op::Bool(b) => {
                let _ = writeln!(out, "{b}");
            }
            Op::Unit => {
                let _ = writeln!(out, "()");
            }
            Op::Null => {
                let _ = writeln!(out, "null: {}", i.ty.name());
            }
            Op::Param(n) => {
                let _ = writeln!(out, "param {n}");
            }
            Op::Take(n) => {
                let _ = writeln!(out, "take param {n}: {}", i.ty.name());
            }
            Op::Bin(op, a, b) => {
                let _ = writeln!(out, "{a} {} {b}: {}", op.symbol(), i.ty.name());
            }
            Op::Un(op, a) => {
                let _ = writeln!(out, "{op:?} {a}: {}", i.ty.name());
            }
            Op::Convert(a) => {
                let _ = writeln!(out, "convert {a}: {}", i.ty.name());
            }
            Op::Call { callee, args, takes, moves, views, .. } => {
                let a: Vec<String> = args.iter().enumerate().map(|(k, v)| if moves[k] { format!("move {v}") } else if takes[k] { format!("lend {v}") } else { v.to_string() }).collect();
                let _ = writeln!(out, "call fn#{callee}{}({}): {}", if views.is_empty() { "" } else { ".view" }, a.join(", "), i.ty.name());
            }
            Op::Make(xs) => {
                let a: Vec<String> = xs.iter().map(|v| v.to_string()).collect();
                let _ = writeln!(out, "make({}): {}", a.join(", "), i.ty.name());
            }
            Op::Pack { parts, moves } => {
                let a: Vec<String> = parts.iter().zip(moves).map(|(v, m)| format!("{}{v}", if *m { "move " } else { "" })).collect();
                let _ = writeln!(out, "pack({}): {}", a.join(", "), i.ty.name());
            }
            Op::Get(v, k) => {
                let _ = writeln!(out, "{v}.{k}: {}", i.ty.name());
            }
            Op::Part(v, k) => {
                let _ = writeln!(out, "part {v}.{k}: {}", i.ty.name());
            }
            Op::Share(v) => {
                let _ = writeln!(out, "share {v}: {}", i.ty.name());
            }
            Op::Len(v) => {
                let _ = writeln!(out, "len {v}: {}", i.ty.name());
            }
            Op::Reduce(p, t, _) => {
                let _ = writeln!(out, "reduce {p:?} {}: {}", t.show(), i.ty.name());
            }
            Op::Map(t) => {
                let _ = writeln!(out, "map {}: {}", t.show(), i.ty.name());
            }
            Op::Drop(v) => {
                let _ = writeln!(out, "drop {v}");
            }
            Op::Record { tid, fields, .. } => {
                let a: Vec<String> = fields.iter().map(|v| v.to_string()).collect();
                let _ = writeln!(out, "record #{tid}({}): {}", a.join(", "), i.ty.name());
            }
            Op::Field { base, k, borrow, take, .. } => {
                let _ = writeln!(out, "{}{base}.field {k}: {}", if *borrow { "borrow " } else if *take { "take " } else { "" }, i.ty.name());
            }
            Op::Put { list, index, value, moved } => {
                let _ = writeln!(out, "put {}{list}[{index}] = {value}: {}", if *moved { "move " } else { "" }, i.ty.name());
            }
            Op::Push { list, value, moved } => {
                let _ = writeln!(out, "push {}{list}, {value}: {}", if *moved { "move " } else { "" }, i.ty.name());
            }
            Op::Concat { list, value, moved } => {
                let _ = writeln!(out, "concat {}{list}, {value}: {}", if *moved { "move " } else { "" }, i.ty.name());
            }
            Op::Check(c, msg) => {
                let _ = writeln!(out, "check {c}: {msg:?}");
            }
            Op::Join(ps) => {
                let a: Vec<String> = ps
                    .iter()
                    .map(|p| match p {
                        Piece::Whole(v) => format!("{v}"),
                        Piece::Own(v) => format!("move {v}"),
                        Piece::Take(l, n) => format!("{l} ↑ {n}"),
                        Piece::Drop(l, n) => format!("{l} ↓ {n}"),
                        Piece::Num(x) => format!("[{x}]"),
                        Piece::Map(t) => format!("map {}", t.show()),
                        Piece::Part(l, at, n) => format!("{l}[{at} +{n}]"),
                    })
                    .collect();
                let _ = writeln!(out, "join {}: {}", a.join(", "), i.ty.name());
            }
            Op::With { base, fields, moved, changes, .. } => {
                let mut a: Vec<String> = fields.iter().map(|(k, v)| format!(".{k} = {v}")).collect();
                for (k, cs) in changes {
                    let c: Vec<String> = cs
                        .iter()
                        .map(|c| match c {
                            Change::Put(i, x) => format!("put [{i}] = {x}"),
                            Change::Push(x) => format!("push {x}"),
                            Change::Concat(x) => format!("concat {x}"),
                            Change::Fill(x, n) => format!("fill {x} × {n}"),
                            Change::Short(x) => format!("append short {x}"),
                        })
                        .collect();
                    a.push(format!(".{k} changed by {}", c.join(", ")));
                }
                let _ = writeln!(out, "{}{base} with {}: {}", if *moved { "move " } else { "" }, a.join(", "), i.ty.name());
            }
            Op::MapCell { map, key, default, uses, moved, .. } => {
                let a: Vec<String> = uses.iter().map(|(n, v, _)| format!("{n}={v}")).collect();
                let d = default.map(|d| format!(" or {d}")).unwrap_or_default();
                let _ = writeln!(out, "{}{map} with [{key}]{d} = embed({}): {}", if *moved { "move " } else { "" }, a.join(", "), i.ty.name());
            }
            Op::Embed { uses, lazies, moves, .. } => {
                let mut a: Vec<String> = uses.iter().zip(moves).map(|((n, v, _), m)| format!("{}{n}={v}", if *m { "move " } else { "" })).collect();
                a.extend(lazies.iter().map(|(n, _)| format!("{n}=lazy")));
                let _ = writeln!(out, "embed({}): {}", a.join(", "), i.ty.name());
            }
            Op::Index(v, k, _, borrow) => {
                let _ = writeln!(out, "{}{v}[{k}]: {}", if *borrow { "borrow " } else { "" }, i.ty.name());
            }
            Op::Set(v, k, x) => {
                let _ = writeln!(out, "{v} with .{k} = {x}: {}", i.ty.name());
            }
            Op::GetAt(v, k) => {
                let _ = writeln!(out, "{v}[{k}]: {}", i.ty.name());
            }
            Op::SetAt(v, k, x) => {
                let _ = writeln!(out, "{v} with [{k}] = {x}: {}", i.ty.name());
            }
            Op::Loop { init, var, count, index, done, step, extra, .. } => {
                let ex = if extra.is_empty() { String::new() } else { format!(" carrying ({})", extra.iter().map(|v| v.to_string()).collect::<Vec<_>>().join(", ")) };
                match count {
                    Some(n) => {
                        let ix = index.map(|k| format!(" (step {k})")).unwrap_or_default();
                        let _ = writeln!(out, "loop {var} = {init}{ex}, {n} times{ix}: {} {{", i.ty.name());
                    }
                    None => {
                        let _ = writeln!(out, "loop {var} = {init}{ex}: {} {{", i.ty.name());
                    }
                }
                if let Some(d) = done {
                    let _ = writeln!(out, "{pad}  until:");
                    region(out, d, depth + 1);
                }
                let _ = writeln!(out, "{pad}  step:");
                region(out, step, depth + 1);
                let _ = writeln!(out, "{pad}}}");
            }
            Op::If { cond, then, els } => {
                let _ = writeln!(out, "if {cond}: {} {{", i.ty.name());
                region(out, then, depth + 1);
                let _ = writeln!(out, "{pad}}} else {{");
                region(out, els, depth + 1);
                let _ = writeln!(out, "{pad}}}");
            }
        }
    }
    if let Some(v) = r.result {
        let _ = writeln!(out, "{pad}yield {v}");
    }
}

// ---- checking ----------------------------------------------------------------

/// Checks that every value is defined once, before it is used, in a region
/// that encloses the use, and that operands have the types the operations
/// need. Run after lowering (and later after every pass).
/// A tree's leaves are lists, its scalars numbers, and `⍳`'s length an i64.
fn tree_ok(f: &Function, t: &Tree, types: &[Option<Ty>], scope: &[Val]) -> Result<(), String> {
    let ty = |v: Val| {
        if !scope.contains(&v) {
            return Err(format!("{}: {v} is used where it is not defined", f.name));
        }
        types.get(v.0 as usize).copied().flatten().ok_or_else(|| format!("{}: {v} has no type", f.name))
    };
    match t {
        Tree::Leaf(v, _) if !matches!(ty(*v)?, Ty::List(_)) => Err(format!("{}: {v} read element-wise is not a list", f.name)),
        Tree::Scalar(v) if !matches!(ty(*v)?, Ty::I64 | Ty::F64 | Ty::Int(_) | Ty::F32) => Err(format!("{}: {v} is not a number", f.name)),
        Tree::Iota(v) if ty(*v)? != Ty::I64 => Err(format!("{}: ⍳ of {v}, not an i64", f.name)),
        Tree::Bin(_, a, b) => tree_ok(f, a, types, scope).and(tree_ok(f, b, types, scope)),
        Tree::Un(_, a) | Tree::Narrow(_, a) => tree_ok(f, a, types, scope),
        Tree::Ast { uses, .. } => {
            for (_, v, t) in uses {
                if ty(*v)? != *t {
                    return Err(format!("{}: a tree's syntax reads {v} as another type", f.name));
                }
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

pub fn verify(f: &Function) -> Result<(), String> {
    let mut types: Vec<Option<Ty>> = vec![None; f.values as usize];
    let mut scope: Vec<Val> = Vec::new();
    verify_region(f, &f.body, &mut types, &mut scope)?;
    if let Some(v) = f.body.result {
        let t = types[v.0 as usize].ok_or_else(|| format!("{}: the result {v} is not defined", f.name))?;
        if t != f.ret {
            return Err(format!("{}: yields {} for a {} result", f.name, t.name(), f.ret.name()));
        }
    }
    Ok(())
}

fn verify_region(f: &Function, r: &Region, types: &mut Vec<Option<Ty>>, scope: &mut Vec<Val>) -> Result<(), String> {
    let mark = scope.len();
    let seen = |scope: &Vec<Val>, v: Val| scope.contains(&v);
    for i in &r.insts {
        let ty = |v: Val, types: &Vec<Option<Ty>>| -> Result<Ty, String> {
            if !seen(scope, v) {
                return Err(format!("{}: {v} is used where it is not defined", f.name));
            }
            types[v.0 as usize].ok_or_else(|| format!("{}: {v} has no type", f.name))
        };
        match &i.op {
            Op::Int(_) | Op::Float(_) | Op::Bool(_) | Op::Unit => {}
            Op::Null => {
                if !matches!(i.ty, Ty::List(_) | Ty::Rec(_)) {
                    return Err(format!("{}: null {} is not a list or record", f.name, i.dst));
                }
            }
            Op::Param(n) | Op::Take(n) => {
                let want = f.params.get(*n as usize).map(|p| p.1).ok_or_else(|| format!("{}: no parameter {n}", f.name))?;
                if want != i.ty {
                    return Err(format!("{}: parameter {n} is {}, not {}", f.name, want.name(), i.ty.name()));
                }
            }
            Op::Bin(_, a, b) => {
                ty(*a, types)?;
                ty(*b, types)?;
            }
            Op::Check(c, _) => {
                if ty(*c, types)? != Ty::Bool {
                    return Err(format!("{}: a check of {c}, not a truth value", f.name));
                }
            }
            Op::Un(_, a) => {
                ty(*a, types)?;
            }
            Op::Convert(a) => {
                if !ty(*a, types)?.is_num() || !i.ty.is_num() {
                    return Err(format!("{}: convert {} of a value that is not a number", f.name, i.dst));
                }
            }
            Op::Tag(v) => {
                if !matches!(ty(*v, types)?, Ty::Rec(mimic_check::types::Ty::Obj(_))) || i.ty != Ty::I64 {
                    return Err(format!("{}: {} the variant of {v}, not a union on the heap", f.name, i.dst));
                }
            }
            Op::TextIs(v, _) | Op::Route(v, _) => {
                if !matches!(ty(*v, types)?, Ty::List(mimic_check::types::Ty::Arr(mimic_check::types::El::Char, _))) || i.ty != Ty::Bool {
                    return Err(format!("{}: {} tests {v}, not a text, as a text", f.name, i.dst));
                }
            }
            Op::RouteSpans(v, _) => {
                if !matches!(ty(*v, types)?, Ty::List(mimic_check::types::Ty::Arr(mimic_check::types::El::Char, _))) || i.ty != Ty::I64 {
                    return Err(format!("{}: {} the captures of {v}, not a text", f.name, i.dst));
                }
            }
            Op::RouteCap(v, at, _) => {
                let text = |t: Ty| matches!(t, Ty::List(mimic_check::types::Ty::Arr(mimic_check::types::El::Char, _)));
                if !text(ty(*v, types)?) || ty(*at, types)? != Ty::I64 || !(text(i.ty) || matches!(i.ty, Ty::I64 | Ty::F64)) {
                    return Err(format!("{}: {} a capture of {v}, not a text, or not a text or number", f.name, i.dst));
                }
            }
            Op::MapFind { map, key, of } => {
                let vt = map_val_ty(*of).ok_or_else(|| format!("{}: a lookup {} in a map of other kinds", f.name, i.dst))?;
                if ty(*map, types)? != Ty::Rec(*of) || !map_put_ok(*of, ty(*key, types)?, vt) || i.ty != Ty::I64 {
                    return Err(format!("{}: a lookup {} in a map of other kinds", f.name, i.dst));
                }
            }
            Op::MapAt { map, entry, of } => {
                if ty(*map, types)? != Ty::Rec(*of) || ty(*entry, types)? != Ty::I64 || map_val_ty(*of) != Some(i.ty) {
                    return Err(format!("{}: a map's entry {} of other kinds", f.name, i.dst));
                }
            }
            Op::IsOk(v) | Op::Payload(v) => {
                if !matches!(ty(*v, types)?, Ty::Rec(mimic_check::types::Ty::Obj(_))) || (matches!(i.op, Op::IsOk(_)) && i.ty != Ty::Bool) {
                    return Err(format!("{}: {} of {v}, not an Option or Result on the heap", f.name, i.dst));
                }
            }
            Op::Make(args) => {
                for a in args {
                    ty(*a, types)?;
                }
            }
            Op::Call { args, takes, moves, views, .. } => {
                for a in args {
                    ty(*a, types)?;
                }
                if takes.len() != args.len() || moves.len() != args.len() || moves.iter().zip(takes).any(|(m, t)| *m && !t) {
                    return Err(format!("{}: a call {} moves an argument its callee does not take", f.name, i.dst));
                }
                // (a view: the list it reads, not taken over; its offset
                // and length numbers after the arguments)
                let n = views.len();
                let extra = 2 * views.iter().filter(|v| **v).count();
                if !views.is_empty()
                    && (args.len() != n + extra
                        || views.iter().enumerate().any(|(k, v)| *v && (takes[k] || !matches!(ty(args[k], types).ok(), Some(Ty::List(t)) if views::viewable(t))))
                        || args[n..].iter().any(|a| ty(*a, types).ok() != Some(Ty::I64)))
                {
                    return Err(format!("{}: a call {} hands views it does not describe", f.name, i.dst));
                }
            }
            Op::Embed { uses, .. } => {
                for (_, a, t) in uses {
                    if ty(*a, types)? != *t {
                        return Err(format!("{}: an embedded expression reads {a} as another type", f.name));
                    }
                }
            }
            Op::Len(v) => {
                if !matches!(ty(*v, types)?, Ty::List(_)) {
                    return Err(format!("{}: {v} is not a list", f.name));
                }
            }
            Op::Reduce(_, t, el) => {
                let want = if *el == mimic_check::types::El::F64 { Ty::F64 } else { Ty::I64 };
                if i.ty != want {
                    return Err(format!("{}: a reduction of {el:?} giving {}", f.name, i.ty.name()));
                }
                tree_ok(f, t, types, scope)?;
            }
            Op::Map(t) => {
                if !matches!(i.ty, Ty::List(_)) {
                    return Err(format!("{}: a map giving {}", f.name, i.ty.name()));
                }
                tree_ok(f, t, types, scope)?;
            }
            Op::Drop(v) => {
                if !matches!(ty(*v, types)?, Ty::List(_) | Ty::Rec(_)) {
                    return Err(format!("{}: drop of {v}, not on the heap", f.name));
                }
            }
            Op::Record { fields, moves, .. } => {
                if moves.len() != fields.len() {
                    return Err(format!("{}: a record {} with moves not one per field", f.name, i.dst));
                }
                for v in fields {
                    ty(*v, types)?;
                }
                if !matches!(i.ty, Ty::Rec(_)) {
                    return Err(format!("{}: a record giving {}", f.name, i.ty.name()));
                }
            }
            Op::Field { base, .. } => {
                if !matches!(ty(*base, types)?, Ty::Rec(_)) {
                    return Err(format!("{}: a field of {base}, not a record", f.name));
                }
            }
            // (a record, a text or a list into a list of them)
            Op::Put { list, index, value, .. } if matches!(i.ty, Ty::List(mimic_check::types::Ty::Arr(mimic_check::types::El::Obj(_) | mimic_check::types::El::Str | mimic_check::types::El::Rows(_), 0))) => {
                if ty(*list, types)? != i.ty || ty(*index, types)? != Ty::I64 || !matches!(ty(*value, types)?, Ty::Rec(_) | Ty::List(_) | Ty::Agg(_)) {
                    return Err(format!("{}: put {} of a value not on the heap or in registers", f.name, i.dst));
                }
            }
            Op::MapCell { map, key, default, uses, .. } => {
                let Ty::Rec(m) = i.ty else { return Err(format!("{}: a map cell {} not of a map", f.name, i.dst)) };
                let vt = match m {
                    mimic_check::types::Ty::Map(id) => match mimic_check::types::map_kv(id).1 {
                        mimic_check::types::Ty::I64 => Some(Ty::I64),
                        mimic_check::types::Ty::F64 => Some(Ty::F64),
                        mimic_check::types::Ty::Bool => Some(Ty::Bool),
                        _ => None,
                    },
                    _ => None,
                };
                let Some(vt) = vt else { return Err(format!("{}: a map cell {} not of a map", f.name, i.dst)) };
                if ty(*map, types)? != i.ty || !map_put_ok(m, ty(*key, types)?, vt) || default.is_some_and(|d| ty(d, types).ok() != Some(vt)) {
                    return Err(format!("{}: a map cell {} of other kinds", f.name, i.dst));
                }
                for (_, v, t) in uses {
                    if ty(*v, types)? != *t || !matches!(t, Ty::I64 | Ty::F64 | Ty::Bool | Ty::Int(_) | Ty::F32 | Ty::Cplx(_) | Ty::List(_)) {
                        return Err(format!("{}: a map cell {} reads {v}, not a number", f.name, i.dst));
                    }
                }
            }
            // (a number or a truth value into a map)
            Op::Put { list, index, value, .. } if matches!(i.ty, Ty::Rec(mimic_check::types::Ty::Map(_))) => {
                let Ty::Rec(m) = i.ty else { unreachable!() };
                if ty(*list, types)? != i.ty || !map_put_ok(m, ty(*index, types)?, ty(*value, types)?) {
                    return Err(format!("{}: put {} into a map of other kinds", f.name, i.dst));
                }
            }
            Op::Put { list, index, value, .. } => {
                if ty(*list, types)? != i.ty || ty(*index, types)? != Ty::I64 || !value_fits(ty(*value, types)?, i.ty) {
                    return Err(format!("{}: put {} is not of a list of i64, bytes or f64", f.name, i.dst));
                }
            }
            // (a record or a list onto a list of them)
            Op::Push { list, value, .. } if matches!(i.ty, Ty::List(mimic_check::types::Ty::Arr(mimic_check::types::El::Obj(_) | mimic_check::types::El::Rows(_), 0))) => {
                if ty(*list, types)? != i.ty || !matches!(ty(*value, types)?, Ty::Rec(_) | Ty::List(_) | Ty::Agg(_)) {
                    return Err(format!("{}: push {} of a value not on the heap or in registers", f.name, i.dst));
                }
            }
            Op::Push { list, value, .. } => {
                if ty(*list, types)? != i.ty || !value_fits(ty(*value, types)?, i.ty) {
                    return Err(format!("{}: push {} is not of a list of i64, bytes or f64", f.name, i.dst));
                }
            }
            Op::Join(ps) => {
                let list = Ty::List(mimic_check::types::Ty::Arr(mimic_check::types::El::I64, 0));
                // (a list of f64: of numbers alone)
                let floats = Ty::List(mimic_check::types::Ty::Arr(mimic_check::types::El::F64, 0));
                let bytes = Ty::List(mimic_check::types::Ty::Arr(mimic_check::types::El::U8, 0));
                for p in ps {
                    let ok = match p {
                        // (bytes: whole lists of bytes or of i64 and numbers, each checked)
                        Piece::Whole(l) | Piece::Own(l) if i.ty == bytes => ty(*l, types)? == bytes || ty(*l, types)? == list,
                        Piece::Num(x) if i.ty == bytes => ty(*x, types)? == Ty::I64,
                        // (a view's elements: alone, of its list's kind, or bytes among bytes)
                        Piece::Part(l, at, n) => matches!(i.ty, Ty::List(t) if views::viewable(t)) && ty(*l, types)? == i.ty && (i.ty == bytes || ps.len() == 1) && ty(*at, types)? == Ty::I64 && ty(*n, types)? == Ty::I64,
                        Piece::Whole(l) | Piece::Own(l) => ty(*l, types)? == list && i.ty == list,
                        Piece::Take(l, n) | Piece::Drop(l, n) => ty(*l, types)? == list && ty(*n, types)? == Ty::I64 && i.ty == list,
                        Piece::Num(x) => (ty(*x, types)? == Ty::I64 && i.ty == list) || (ty(*x, types)? == Ty::F64 && i.ty == floats),
                        // (a map of the join's kind of numbers: i64 or bytes)
                        Piece::Map(t) => {
                            tree_ok(f, t, types, scope)?;
                            i.ty == list || i.ty == bytes
                        }
                    };
                    if !ok {
                        return Err(format!("{}: join {} is not of lists of i64 or numbers of f64", f.name, i.dst));
                    }
                }
            }
            Op::Concat { list, value, .. } => {
                // (or onto bytes, of bytes or numbers: the code generator's
                // proven bytes, each number checked where it is stored)
                let bytes = Ty::List(mimic_check::types::Ty::Arr(mimic_check::types::El::U8, 0));
                let onto_bytes = i.ty == bytes && ty(*list, types)? == bytes && (i64_list(ty(*value, types)?) || ty(*value, types)? == bytes);
                if !onto_bytes && (ty(*list, types)? != i.ty || !i64_list(ty(*value, types)?) || i.ty != Ty::List(mimic_check::types::Ty::Arr(mimic_check::types::El::I64, 0))) {
                    return Err(format!("{}: concat {} is not of lists of i64", f.name, i.dst));
                }
            }
            Op::With { base, fields, moves, changes, .. } => {
                for (_, cs) in changes {
                    for c in cs {
                        if let Change::Concat(v) = c {
                            if !i64_list(ty(*v, types)?) && ty(*v, types)? != Ty::List(mimic_check::types::Ty::Arr(mimic_check::types::El::U8, 0)) {
                                return Err(format!("{}: a `concat` in `with` {} of {v}, not a list of i64", f.name, i.dst));
                            }
                            continue;
                        }
                        if let Change::Short(v) = c {
                            if !matches!(ty(*v, types)?, Ty::Agg(a) if short_list(a).is_some_and(|(el, n)| el == mimic_check::types::El::I64 && n >= 2)) {
                                return Err(format!("{}: a short append in `with` {} of {v}, not a length and numbers", f.name, i.dst));
                            }
                            continue;
                        }
                        for v in c.vals() {
                            if ty(v, types)? != Ty::I64 {
                                return Err(format!("{}: a change in `with` {} by {v}, not an i64", f.name, i.dst));
                            }
                        }
                    }
                }
                if moves.len() != fields.len() {
                    return Err(format!("{}: a `with` {} with moves not one per field", f.name, i.dst));
                }
                if ty(*base, types)? != i.ty || !matches!(i.ty, Ty::Rec(_)) {
                    return Err(format!("{}: `with` on {base}, not a record of its type", f.name));
                }
                for (_, v) in fields {
                    ty(*v, types)?;
                }
            }
            Op::Index(v, k, _, _) => {
                if !matches!(ty(*v, types)?, Ty::List(_)) || ty(*k, types)? != Ty::I64 {
                    return Err(format!("{}: {v}[{k}] is not a list indexed by an i64", f.name));
                }
            }
            Op::Get(v, _) => {
                if !matches!(ty(*v, types)?, Ty::Agg(_) | Ty::Parts(_)) {
                    return Err(format!("{}: {v} has no parts", f.name));
                }
            }
            Op::Pack { parts, moves } => {
                let Ty::Parts(mimic_check::types::Ty::Tup(t)) = i.ty else { return Err(format!("{}: a pack {} not of parts", f.name, i.dst)) };
                let es = mimic_check::types::tuple_elems(t);
                if es.len() != parts.len() || moves.len() != parts.len() {
                    return Err(format!("{}: the pack {} has another number of parts", f.name, i.dst));
                }
                for v in parts {
                    ty(*v, types)?;
                }
            }
            Op::Part(v, _) => {
                if !matches!(ty(*v, types)?, Ty::Parts(_)) {
                    return Err(format!("{}: {v} is not the parts a call gave", f.name));
                }
            }
            Op::Share(v) => {
                if ty(*v, types)? != i.ty || !matches!(i.ty, Ty::List(_) | Ty::Rec(_)) {
                    return Err(format!("{}: {v} shared is not a list or record of its type", f.name));
                }
            }
            Op::GetAt(v, k) | Op::SetAt(v, k, _) => {
                if !matches!(ty(*v, types)?, Ty::Agg(t) if short_list(t).is_some()) || ty(*k, types)? != Ty::I64 {
                    return Err(format!("{}: {v}[{k}] is not a short list indexed by an i64", f.name));
                }
            }
            Op::Set(v, _, x) => {
                if !matches!(ty(*v, types)?, Ty::Agg(_)) {
                    return Err(format!("{}: {v} has no parts", f.name));
                }
                ty(*x, types)?;
            }
            Op::Loop { init, var, count, index, done, step, extra, .. } => {
                for x in extra {
                    if !matches!(ty(*x, types)?, Ty::I64 | Ty::F64 | Ty::Bool | Ty::Int(_) | Ty::F32 | Ty::Cplx(_)) {
                        return Err(format!("{}: the loop {} carries {x}, not a number", f.name, i.dst));
                    }
                }
                let st = ty(*init, types)?;
                if st != i.ty {
                    return Err(format!("{}: the loop {} starts as another type", f.name, i.dst));
                }
                if let Some(n) = count
                    && ty(*n, types)? != Ty::I64
                {
                    return Err(format!("{}: the loop {} counts with a value that is not an i64", f.name, i.dst));
                }
                // the state: defined by the loop, seen inside it
                let vd = var.0 as usize;
                if vd >= types.len() || types[vd].is_some() {
                    return Err(format!("{}: the loop's state {var} is defined twice", f.name));
                }
                types[vd] = Some(st);
                scope.push(*var);
                if let Some(d) = done {
                    verify_region(f, d, types, scope)?;
                    let v = d.result.ok_or_else(|| format!("{}: the loop's until yields nothing", f.name))?;
                    if types[v.0 as usize] != Some(Ty::Bool) {
                        return Err(format!("{}: the loop's until is not a truth value", f.name));
                    }
                }
                // the step's index: defined by the loop, seen by its step
                if let Some(k) = index {
                    let kd = k.0 as usize;
                    if count.is_none() || kd >= types.len() || types[kd].is_some() {
                        return Err(format!("{}: the loop's index {k} is defined twice, or it has no count", f.name));
                    }
                    types[kd] = Some(Ty::I64);
                    scope.push(*k);
                }
                verify_region(f, step, types, scope)?;
                let v = step.result.ok_or_else(|| format!("{}: the loop's step yields nothing", f.name))?;
                if types[v.0 as usize] != Some(st) {
                    return Err(format!("{}: the loop's step yields another type", f.name));
                }
                scope.retain(|x| x != var && Some(*x) != *index);
            }
            Op::If { cond, then, els } => {
                if ty(*cond, types)? != Ty::Bool {
                    return Err(format!("{}: the condition {cond} is not a truth value", f.name));
                }
                for b in [then, els] {
                    verify_region(f, b, types, scope)?;
                    if i.ty != Ty::Unit {
                        let v = b.result.ok_or_else(|| format!("{}: a branch of {} yields nothing", f.name, i.dst))?;
                        if types[v.0 as usize] != Some(i.ty) {
                            return Err(format!("{}: a branch of {} yields another type", f.name, i.dst));
                        }
                    }
                }
            }
        }
        let d = i.dst.0 as usize;
        if d >= types.len() {
            return Err(format!("{}: {} is past the function's values", f.name, i.dst));
        }
        if types[d].is_some() {
            return Err(format!("{}: {} is defined twice", f.name, i.dst));
        }
        types[d] = Some(i.ty);
        scope.push(i.dst);
    }
    if let Some(v) = r.result
        && !seen(scope, v)
    {
        return Err(format!("{}: yields {v}, which is not defined here", f.name));
    }
    scope.truncate(mark);
    Ok(())
}

/// A list of i64 or of bytes.
fn int_list(t: Ty) -> bool {
    num_list(t) == Some(Ty::I64)
}

/// A list `put` and `push` store numbers into (of i64 or of bytes, their
/// numbers i64; of f64): the type of those numbers.
fn num_list(t: Ty) -> Option<Ty> {
    match t {
        Ty::List(mimic_check::types::Ty::Arr(mimic_check::types::El::I64 | mimic_check::types::El::U8, 0)) => Some(Ty::I64),
        Ty::List(mimic_check::types::Ty::Arr(mimic_check::types::El::F64, 0)) => Some(Ty::F64),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mimic_syntax::Span;

    fn inst(dst: u32, ty: Ty, op: Op) -> Inst {
        Inst { dst: Val(dst), ty, op, span: Span::default() }
    }

    fn func(insts: Vec<Inst>, result: u32, values: u32) -> Function {
        Function { name: "f".into(), params: vec![("a".into(), Ty::I64)], ret: Ty::I64, body: Region { insts, result: Some(Val(result)) }, values, inlined: Vec::new(), stack: Vec::new(), ret_block: None }
    }

    #[test]
    fn verify_accepts_a_good_function() {
        let f = func(vec![inst(0, Ty::I64, Op::Param(0)), inst(1, Ty::I64, Op::Int(1)), inst(2, Ty::I64, Op::Bin(BinOp::Add, Val(0), Val(1)))], 2, 3);
        assert_eq!(verify(&f), Ok(()));
        assert!(f.to_string().contains("%2 = %0 + %1: i64"), "{f}");
    }

    #[test]
    fn verify_rejects_a_value_defined_twice() {
        let f = func(vec![inst(0, Ty::I64, Op::Param(0)), inst(0, Ty::I64, Op::Int(1))], 0, 1);
        assert!(verify(&f).unwrap_err().contains("defined twice"));
    }

    #[test]
    fn verify_rejects_a_use_before_its_definition() {
        let f = func(vec![inst(0, Ty::I64, Op::Bin(BinOp::Add, Val(1), Val(1))), inst(1, Ty::I64, Op::Int(1))], 0, 2);
        assert!(verify(&f).unwrap_err().contains("not defined"));
    }

    #[test]
    fn verify_rejects_a_value_from_inside_a_branch() {
        // %2 is defined in the `then` region: it does not exist after the `if`
        let then = Region { insts: vec![inst(2, Ty::I64, Op::Int(5))], result: Some(Val(2)) };
        let els = Region { insts: vec![inst(3, Ty::I64, Op::Int(6))], result: Some(Val(3)) };
        let f = func(
            vec![inst(0, Ty::I64, Op::Param(0)), inst(1, Ty::Bool, Op::Bool(true)), inst(4, Ty::I64, Op::If { cond: Val(1), then, els }), inst(5, Ty::I64, Op::Bin(BinOp::Add, Val(2), Val(4)))],
            5,
            6,
        );
        assert!(verify(&f).unwrap_err().contains("%2"));
    }

    #[test]
    fn verify_rejects_a_condition_that_is_not_a_truth_value() {
        let then = Region { insts: vec![], result: Some(Val(0)) };
        let els = Region { insts: vec![], result: Some(Val(0)) };
        let f = func(vec![inst(0, Ty::I64, Op::Param(0)), inst(1, Ty::I64, Op::If { cond: Val(0), then, els })], 1, 2);
        assert!(verify(&f).unwrap_err().contains("truth value"));
    }

    fn list() -> Ty {
        Ty::List(mimic_check::types::Ty::Arr(mimic_check::types::El::I64, 0))
    }

    #[test]
    fn verify_owned_accepts_a_list_released_after_its_last_read() {
        let f = func(vec![inst(0, list(), Op::Null), inst(1, Ty::I64, Op::Len(Val(0))), inst(2, Ty::Unit, Op::Drop(Val(0)))], 1, 3);
        assert_eq!(verify_owned(&f), Ok(()));
    }

    #[test]
    fn verify_owned_rejects_a_read_after_a_release() {
        let f = func(vec![inst(0, list(), Op::Null), inst(1, Ty::Unit, Op::Drop(Val(0))), inst(2, Ty::I64, Op::Len(Val(0)))], 2, 3);
        assert!(verify_owned(&f).unwrap_err().contains("after it was released"));
    }

    #[test]
    fn verify_owned_rejects_a_list_handed_over_twice() {
        let push = |dst: u32, l: u32| inst(dst, list(), Op::Push { list: Val(l), value: Val(1), moved: true });
        let f = func(vec![inst(0, list(), Op::Null), inst(1, Ty::I64, Op::Int(3)), push(2, 0), inst(3, Ty::Unit, Op::Drop(Val(0))), inst(4, Ty::I64, Op::Len(Val(2)))], 4, 5);
        // (the drop reads it after the push took it)
        assert!(verify_owned(&f).unwrap_err().contains("%3 reads %0 after it was released or handed over"));
    }

    #[test]
    fn verify_owned_rejects_a_loop_releasing_what_it_did_not_make() {
        // %0 made before the loop, released by its step: at every step
        let step = Region { insts: vec![inst(4, Ty::Unit, Op::Drop(Val(0))), inst(5, Ty::I64, Op::Bin(BinOp::Add, Val(2), Val(1)))], result: Some(Val(5)) };
        let lp = Op::Loop { init: Val(1), var: Val(2), count: Some(Val(1)), index: Some(Val(3)), done: None, step, moved: false, extra: Vec::new() };
        let f = func(vec![inst(0, list(), Op::Null), inst(1, Ty::I64, Op::Int(3)), inst(6, Ty::I64, lp)], 6, 7);
        assert_eq!(verify(&f), Ok(()));
        assert!(verify_owned(&f).unwrap_err().contains("at every step"));
    }

    #[test]
    fn passes_named_for_skipping_are_the_passes() {
        assert!(PASSES.contains(&"own") && PASSES.contains(&"escape") && !skipped("own"));
    }
}

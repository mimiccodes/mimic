//! Hot loops' code layout, for studies: `MIMIC_LOOP_ALIGN=nofall:6` makes
//! every block that no block falls into (the first block of a loop entered
//! by a jump, a branch's target after a jump over it) start a 64-byte line
//! (LLVM's `-align-all-nofallthru-blocks`; `nofall:4` and `nofall:5` for 16
//! and 32 bytes). Not by default.
//!
//! LLVM aligns a loop's first block to the target's preferred loop
//! alignment, 16 bytes on x86 and on Apple's cores, and only when it takes
//! the loop for hot. A hot loop of 20 to 60 bytes aligned to 16 crosses a
//! 64-byte line in some layouts and not in others, so its speed can move
//! with unrelated code before it (`regex`'s reduction tail, about 6% of
//! cycles on an M3 with the same instructions, #425). With this setting on
//! both sides of a comparison, a move that is only layout goes away: a
//! way to tell one from a real change.
//!
//! Measured as a default (0.4.10, docs/plan/loop-layout.md) and left off:
//! its padding is never run (it follows a block that jumps away), but it
//! made the machine code 27 to 49% larger (`fib`, `json`, `huffman` on
//! macOS), undoing 0.4.10's smaller executables, for speed within noise
//! on most of 24 benchmarks (`regex` 2 to 3% faster on all three systems).
//! Asking every small innermost loop for 64 bytes instead
//! (`llvm.loop.align`) ran the padding at each entry to the loop: `fib`
//! +22% and `diff` +17% instructions on an M3.

/// The option for LLVM's command line, or `None` for LLVM's own layout.
/// (Not for Windows on Arm, whose unwind tables need each function's
/// length when assembling, which padding inside it is not; nor `--size`
/// builds: lib.rs.)
pub(crate) fn llvm_arg() -> Option<std::ffi::CString> {
    let v = std::env::var("MIMIC_LOOP_ALIGN").ok()?;
    let n: u32 = v.strip_prefix("nofall:")?.parse().ok().filter(|n| (4..=6).contains(n))?;
    std::ffi::CString::new(format!("-align-all-nofallthru-blocks={n}")).ok()
}

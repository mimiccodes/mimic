Changed
- A build registers only the LLVM target it compiles for (AArch64, x86, Arm, RISC-V or WebAssembly; every target for any other), not all of them: 0.22 ms where it took 1.3–1.9 ms (12 ms on a first run), measured inside the compiler on an Apple M3 Pro. One LLVM context and target machine per build were already the rule (and one per part of the machine code, for its threads).

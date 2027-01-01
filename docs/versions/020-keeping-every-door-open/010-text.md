## Keeping every door open

Mimic is meant to be able to build any program, from an application to code that runs with no operating system under it. The plan adds capabilities, not particular programs, and every version keeps every kind of program possible. Each step of the plan is checked against these rules (approved by the owner, 2026-11-29):

* **The runtime can be left out.** Everything the runtime gives (the allocator, reference counting, threads, the event loop, the GPU) stays a layer a program can do without or replace, so code can run with no operating system underneath.
* **Every cost can be made visible and forbidden.** What allocates, frees, copies, locks or waits is known to the compiler and reported (`mimic why`, `--copies`); a later step lets a function require none of them, proven.
* **The layout of data can be chosen.** Records and lists keep a layout the compiler can give exactly (C layout, packed, aligned, one array per field), so data can match hardware, files and other languages bit for bit.
* **No feature needs a garbage collector, a JIT or a particular operating system.** What a program needs at run time is what it uses.
* **The safe default has an exact way out.** `let mut`, `unsafe`, `extern` and (later) inline assembly reach the machine directly where safety must give way, marked so the audit can find them.
* **Parallel by default stays the default.** Whatever is added for exact, ordered code never makes the array code around it sequential.

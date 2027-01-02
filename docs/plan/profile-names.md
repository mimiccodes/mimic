# When a program fails: every frame named, crashes placed (0.4.10)

Step 0.4.10, "When a program fails": the profiler names every frame, the
runtime's too; readable crashes (file and line in release builds); the
editor shows the profile inline.

## Where it stands (after #653)

- `mimic profile --json` names compiler-made code after its function and
  line (`main::scale::kernel@14`) and lists any frame left without a name
  (`unnamed`). CI (`checks (linux)`) profiles all 139 corpus programs with
  `tools/profile-names.py` and fails on one: the last run on `dev` found
  none.
- A panic says `file:line` in release builds too. A crash from a signal
  names its function on macOS and Linux, not its file and line; on
  Windows a structured exception says only its code.
- The JSON gives the top functions with their file and line, no stacks.

## The work

1. **Names.** The check also covers macOS, whose runtime and system
   libraries differ (`dladdr` names, no `.symtab`): the corpus profiled on
   macOS in CI too. A frame whose symbol the compiler made for a split
   module part (`.mim.<hex>`) is named as written in the crash report as the
   profiler already does.
2. **Crashes placed.** The compiler writes a table of the program's own
   functions, `symbol → file:line`, as one constant string (no function's
   address taken: nothing kept alive, no code changed, so release programs
   run as before). The crash handler, once it has the function's symbol,
   looks it up: `in main::down (src/main.mim:3)`; for a lambda or kernel
   its own line. This is the function's line, not the faulting
   instruction's (that needs line tables in release builds and a DWARF
   reader in the runtime: left, with the reason, in the gap row).
3. **Windows.** The unhandled-exception filter names the function too, from
   the executable's COFF symbol table (kept in release builds), and says the
   exception as macOS and Linux say the signal (access violation, stack
   overflow, integer division by zero, illegal instruction).
4. **The editor's data.** `mimic profile --json` adds `frames` (every Mimic
   frame seen, with its file, absolute path, line, self and total samples)
   and `stacks` (each distinct stack of frames, outermost first, with its
   samples): time beside each function and a flame graph, without the
   `--top` cut. The format is documented in the manual's profile page.
   Per-line samples stay later (profiling builds would need line tables).

## Checks

- golden `crash_messages`: the stack overflow names `main::down` and
  `deep.mim:3` in debug and release builds on every OS.
- golden: `mimic profile --json` has `frames` and `stacks` consistent with
  `samples`.
- The speed gate stays flat: the table is data only.

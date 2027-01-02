# The front end and the standard library (0.4.10, build time)

The brief for the front end's items of [0.4.10](../versions.md#step-0-4-10):
the prelude checked once per compiler version, only the standard modules a
program uses checked, function bodies checked only when needed, buffers
reused across passes.

## What a small program paid (study, 2027-01-02)

`mimic check --timings` of hello world, one thread, Apple M (a quick build
of `dev` at 9a8a4ebc): 26.6 ms and 106 million instructions, all of it the
standard library's: the prelude's parse read from its cache 4.5 ms, resolve
10.2 ms, normalize 2.4 ms, check 6.4 ms, lower glyphs 2.5 ms; the program's
own parse 0.3 ms and its types 0.1 ms. 638 functions, of which the program
wrote one. A debug build that reuses the build before it (nothing changed)
still paid the same front end, 35.6 ms and 124 million instructions in all.

The prelude's parse is cached already (`MIMIC_PRELUDE_CACHE`), per compiler
version. Function bodies of the standard library are not checked already
(`check_std`), and type inference already walks only the functions reached
from `main`. What is left is whole-program work over every standard
function: each declaration copied into the program, constructors made
values, named arguments made positional, the purity fixpoints, the glyph
lowering's walk, all of them over 27 standard modules a program seldom uses.

## The design

1. **Only the standard modules a program names.** The prelude's cache holds
   its parse in parts: the prelude's own items (the names visible everywhere,
   always read) and each top-level standard module on its own, with the
   standard modules its text names. A build reads the parts list, keeps a
   module when a file of the program names it (a word before `::`, or in a
   `use`), or a module kept names it, and decodes only those parts. The
   modules the compiler itself writes calls to (`math`, `bytes`, from bit
   patterns) are always kept, and a module left out keeps its types (the
   runtime knows the standard types by name, `mim_desc_chan_Sender`, and a
   library's archive holds the whole runtime); a unit test scans the compiler's sources for
   `"<module>::name"` strings and fails when one is not in that list.
   Only `mimic check`, `build`, `run` and `test` trim: the language server,
   `mimic doc` and the other tools load the whole library.
   A program with an error is loaded again with every module, so its
   messages (suggestions that name a standard module) are the same as ever,
   and a module left out by mistake costs one more load, never a wrong
   program. `MIMIC_STD_TRIM=0` loads every module.
2. **Checked once, shipped checked: not made, with the reason.** With the
   unused modules gone, the standard library's share of hello world's
   front end is the prelude's own items (about 200 functions): its parts
   read from the cache 1.5 ms, resolve 2.3 ms, check 1.2 ms, lower glyphs
   0.7 ms, normalize 0.5 ms, some 6 ms and 15 million instructions of a
   debug build's 139 million. Shipping them checked means a second
   serializer, of the checked program (modules, functions and types by
   id, the answered lookups, the purity sets), and the prelude placed first
   so its ids do not move with the program's; the whole-program passes
   (purity, data-function duties, glyph lowering) would still walk the
   program's own functions against it. At most those 6 ms to win, for a
   format that must follow every change to the checker's tables: left for
   when the rest of a small build is that small (its link takes 26 ms).
3. **Bodies only when needed: not made, with the reason.** Type inference
   already walks only the specialisations reached from `main` (or a
   library's exports), and the standard library's bodies are not checked.
   A program's own bodies are all checked because `mimic check` reports
   their errors, reached or not. The 10,000-line generated program reaches
   every function (its `main` calls each module's), so a lazy parse would
   skip nothing there; its read and parse, 70 to 85 ms of 320 to 400, is
   the parser's own speed, not work done twice.
4. **Buffers reused: not made.** No profile showed allocation churn that
   trimming did not remove: the largest copy left, `Program::build` copying
   each function's declaration from the file it was parsed in (the tools
   that show a file, `mimic doc` and the Workbench's outline, read the
   file's tree), is over 230 functions for hello world instead of 638.

## Results

`mimic check --timings`, one thread, M3 Pro, a quick build of the compiler
(instructions from `/usr/bin/time -l`, the whole process):

| Program | Before | After |
|---|---|---|
| hello world, check | 26.6 ms, 106 M instructions | 8.2 ms, 73 M (4 of 27 modules) |
| `regex` (corpus), check | 32.6 ms, 117 M | 11.6 ms, 83 M |
| generated, 10,000 lines, check | 751–763 M | 637–645 M (16 of 27) |
| hello world, `build --debug` (nothing cached but the runtime) | 155 ms, 269 M | 60 ms, 139 M |
| hello world, `build --debug`, reused | 37.7 ms, 122 M | 9.3 ms, 78 M |
| hello world, `build` (release) | 501 ms, 935 M | 342 ms, 693 M |

The release build gains most in code generation: its purity and net plans
and the specialisations for dynamic callers covered every standard
function.

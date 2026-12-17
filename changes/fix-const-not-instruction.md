Fixed
- A compiler built for debugging (`cargo build` without `--release`) stopped with an assertion while describing a variable for the debugger (`let x = 1` in a debug build): the variable's description is now made straight through LLVM, which gives back a debug record, not an instruction.

Added
- Releases for six systems: Linux, macOS and Windows, each on x86-64 and arm64 (`linux-arm64`, `macos-x86_64` and `windows-arm64` are new), each with its runtime precompiled for the machine's CPU levels (neoverse-n1 and the arm64 baseline on arm64 Linux and Windows). The install commands and `mimic upgrade` pick the one for the machine; on Windows on Arm a release without an arm64 build still installs the x86-64 one, under emulation.
- The golden suite runs natively on all six systems (`hosts.yml`: on each push to dev and main), and a release is published only once it passes on every one of them. The release workflow has a dry run that builds, checks and packages everything and publishes nothing.
- `TOOLS=0 tools/build-llvm.sh` builds only what `mimic` links (libraries, headers, llvm-config); the llvm workflow builds the LLVM archives of the three new systems this way.

Fixed
- A native release build on an Intel Mac no longer fails with "unsupported relocation with subtraction expression" (or undefined `….mim.<hash>` symbols) when its code generation is split into parts: a table of relative pointers LLVM makes from a switch is kept in one part with the strings it points at (each gets its own private copy).
- The runtime compiles against an older glibc again (2.28, which the Linux release is built against, and others that declare `memmem` only with `_GNU_SOURCE`): `memmem` is declared for it.

Gaps
- set gaps | Releases ship the toolchain for Linux x86-64, macOS arm64 and Windows x86-64 only | ✅ 0.4.10: releases for Linux, macOS and Windows, each x86-64 and arm64, the golden suite passing natively on all six before a release is published (hosts.yml)

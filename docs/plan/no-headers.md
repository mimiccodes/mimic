# Brief: a program builds on a machine with no C headers (0.4.10)

**Goal.** `mimic build` and `mimic run` of a program that uses no C code of
its own work on a machine with no C headers and no C compiler: a plain
Ubuntu without `build-essential`, a Mac without the Command Line Tools, a
Windows machine without Visual Studio or MinGW. On all six targets (Linux,
macOS and Windows, each x86-64 and arm64).

**Where a build still needs them (study, 2027-01-02).** Since #639 the
runtime comes prebuilt (`mimic-runtime.tar.gz`), so a first build compiles
no C. What is left:

- **Linux (glibc).** The host target is the system's C library: the
  executable is linked by the system compiler driver (`cc`), which needs
  `gcc` and the C library's development files (`crt1.o`, `libc.so`'s
  script), the package that also holds the headers. No `cc`: no executable.
- **macOS.** The link reads `libSystem.tbd` from the SDK, found with
  `xcrun`; without the Command Line Tools there is no SDK, and the build
  fell back to the system `cc`, a shim that only offers to install them.
- **Windows.** Already self-contained: MinGW-w64 is built from the sources
  bundled in `mimic` and linked by the embedded LLD; nothing on `PATH` is
  used.
- **Everywhere:** a runtime the archive does not hold (`mimic profile`'s
  frame-pointer runtime, `--cpu portable`, `MIMIC_RT_BITCODE=0`) and a
  program's own C (`extern "C" include`, C files in a project) are compiled,
  and need a C library's headers.

**Plan.**

1. Linux: when the machine has no system C toolchain (no `cc` on `PATH`,
   or neither the C library's headers nor its `crt1.o`), the host target
   is the same machine with the bundled musl (`<arch>-linux-musl`, a static
   executable), as Windows' host is MinGW. Its runtime, musl, compiler-rt
   and Mbed TLS are compiled by the embedded Clang from bundled sources and
   headers (the first build on such a machine takes longer); the glibc
   runtime in the archive is never used for it.
2. macOS: with no SDK, the link writes the libSystem stub it already writes
   for speed (#590) from the objects' own undefined symbols, with no SDK's
   list to check them against, and links with the embedded LLD. The SDK is
   looked for without running `xcrun` when no developer folder exists
   (running it shows the install dialog).
3. `MIMIC_SYSTEM_C=0` takes that path even on a machine that has the
   system's C tools (switch file), for tests.
4. Where C must still be compiled (the cases above), the error says what
   to install.
5. CI: a job on Linux, macOS and Windows builds and runs hello world and
   corpus programs with the headers out of reach: Linux in a plain
   `ubuntu:24.04` container (no compiler, no headers), macOS with the
   Command Line Tools moved away and an empty developer folder, Windows with only the system
   folder on `PATH`. The release workflow does the same on all six
   targets.

**Not in scope.** Programs with C of their own, frameworks on macOS (ui,
GPU) and OpenSSL on glibc Linux still need the platform's development
files.

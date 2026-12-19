# Foreign function interface

Mimic's dtypes *are* C's dtypes, so calling C needs no wrapper types and passing arrays needs no copies.

## Type mapping

| Mimic | C | Notes |
|---|---|---|
| `i8 i16 i32 i64` | `int8_t … int64_t` | |
| `u8 u16 u32 u64` | `uint8_t … uint64_t` | |
| `isize usize` | `intptr_t size_t` | |
| `f32 f64` | `float double` | |
| `bool` | `bool` | |
| `c_char` | `char` | |
| `cstr` | `const char *` | Mimic strings are always NUL-terminated, so they are passed without a copy. |
| `cptr` | any other pointer: `sqlite3 *`, `FILE *`, `void *` | An opaque C handle. Mimic keeps it as its address and gives it back to C unchanged. It is only meaningful to `extern` functions. |
| `ptr[T]` | `T *` | Points at an array's buffer. Argument position only in M1. |
| `struct` with C layout | `struct` | A record: from a trusted header import, or declared in a hand-written block (`struct pollfd { … }`); see Structs below. |

## Importing C functions (M1)

Everything declared in an `extern "C"` block, written by hand or imported from a header, lives in the namespace **`c::`** of the module that declares it: `c::sqrt(2.0)`, `c::Vec2 { x: 1.0, y: 2.0 }`. Writing the namespace is required, so C calls are always visible in the code, and C names never collide with Mimic's (`c::abs` and `abs`, `c::div` and the `div` operator). Using a C name without it is error E0303, which says to write `c::name`. `extern "C" … as name` chooses another namespace. C++ will get `cpp::` the same way.

```mimic
module main

// Functions known to be memory safe can be marked `trusted`.
trusted extern "C" {
    fn sqrt(x: f64) -> f64
}

extern "C" {
    pub fn strlen(s: cstr) -> usize
    fn memset(p: ptr[u8], v: i32, n: usize)
}

fn main() {
    print(c::sqrt(2.0))                    // trusted: callable anywhere
    print(unsafe { c::strlen("mimic") })   // untrusted: requires unsafe
}
```

* Calls into an untrusted `extern` block must sit inside `unsafe { … }`. This is the **only** use of `unsafe` in Mimic.
* Link libraries through `mim.mim`: `ffi { link = ["portaudio"] }`.
* Extern functions are items like any other. They are private by default and can be made `pub` and re-used by path (`audio::pa_open`).
* An array passed as `ptr[T]` is borrowed for the duration of the call. The caller holds a reference, so the buffer cannot be freed underneath C.
  * C must not keep the pointer after the call returns.
  * C must not write through it unless the array is uniquely owned (`mut` and not shared).

## What C functions do: effects

The compiler decides what may run in parallel from what each function does. It can see inside Mimic code, but not inside C, so an `extern` block can declare its functions' effects with one word after the ABI string:

```mimic
trusted extern "C" pure { fn crc32(crc: u32, buf: ptr[u8], len: usize) -> u32 }
trusted extern "C" concurrent include "libpq-fe.h"
extern "C" ordered { fn syslog(priority: i32, fmt: cstr, ...) }
extern "C" { fn remove(path: cstr) -> i32 }                // sync: the default
```

| Word | Meaning | What the compiler does |
|---|---|---|
| `pure` | No effects at all: the result depends only on the arguments | Calls run in parallel (`¨`, pure functions, interaction nets), may be reordered |
| `concurrent` | Effects that may overlap each other: reads, queries, requests, waiting | `let x = f(…)` becomes an implicit future; `¨` runs calls in parallel |
| `ordered` | Effects in program order that change nothing other calls read: logging, printing | Calls happen in order on the main thread; pending futures keep running |
| `sync` (default) | Changes shared state: files, the environment, the database, anything | Pending implicit futures finish first; everything happens in order |

How the declaration is used:
* **It is a promise the compiler trusts**, like `trusted` is for memory safety. A function declared `pure` or `concurrent` that secretly writes shared state can produce races. When unsure, leave it out: `sync` is always correct, only slower.
* **It covers headers too.** It applies to every function of the block, including those imported with `include`.
* **The runtime uses the same words.** Mimic's own runtime functions, declared with `extern "mimic"`, carry the same annotations. That's how `http::fetch` (concurrent) and `fs::write` (sync) get their behavior. Library authors use the same mechanism for their C bindings.

## Importing C headers directly

No binding code is needed: name the header, and every C function it makes visible becomes an extern declaration. This works the same way C's `#include` does.

```mimic
trusted extern "C" include "math.h"      // the whole header, trusted

extern "C" {
    include "sqlite3.h"                  // inside a block (untrusted: calls need unsafe)
    fn my_extra(x: i32) -> i32           // hand-written declarations still work
}

pub extern "C" include "mylib.h"         // `pub`: other modules reach them as `thismodule::c::…`
extern "C" include "sqlite3.h" as sql    // its own namespace: `sql::sqlite3_open(…)`
```

How the import works:

* **Which Clang and which target.** The header is read by the Clang inside `mimic`, for **the target being built**. So `mimic build --target aarch64-linux` sees musl's headers, `--target wasm32-wasi` sees wasi-libc's, and native macOS builds see the macOS SDK's.
* **Where headers are found.** First next to the source file, then in the project root and in `ffi { include = ["include", "vendor/sqlite"] }` in `mim.mim`, then among the target's system headers.
* **How C types map.** Types are mapped through the target's real data model. For example, `long` is 64-bit on Linux and macOS but 32-bit on wasm32 and Windows, and `size_t` is `usize`.

  | C | Mimic |
  |---|---|
  | `char *`, `const char *` | `cstr` |
  | Returned `const unsigned char *` | `cstr` |
  | Pointers to numbers, as arguments | `ptr[T]` |
  | `T **` out-parameters | `ptr[cptr]`: pass a one-element array, then read element 0 |
  | Every other pointer | `cptr` (opaque handle) |
  | `enum` | `i32` |
  | Typedefs | Resolved to what they stand for |
  | `struct vec2` by value (in a `trusted` import) | the record `Vec2`, see below |

* **Constants.** `#define` constants and `enum` values are imported too: `c::SEEK_END`, `c::EXIT_FAILURE`, `c::M_PI`, `c::GREEN`. Clang computes each value when the header is read (so `_IOR(…)` and `sizeof` in a macro work), and `c::NAME` is replaced by it while compiling, as C does. Integers are `i64` (an unsigned 64-bit value wraps, as a cast in C does), floats `f64`, text `str`.
* **Globals and expression macros.** `extern` variables and macros that stand for an expression (`c::stdout`, `c::errno`) are read through a small generated getter each time they are used, so their value is always current. Integers come back as `i64`, floats as `f64`, `char *` as `cstr`, other pointers as `cptr`. Only the getters a program uses are generated. They can be read, not assigned.
* **Other names for functions.** `#define CreateFile CreateFileA` makes `c::CreateFile` call `CreateFileA`, as in C.
* **The `c::` namespace.** Every function, record and wrapper that comes from C is reached through `c::` (or the block's `as` name). C names keep their spelling, including ones Mimic uses itself: `c::div(17, 5)` from `stdlib.h`, a struct field `t.type`, `c::sum` next to Mimic's `sum`. A wrapper that still cannot be written in Mimic is left out; the rest of the header imports.
* **Name clashes.** Inside a namespace, hand-written declarations win over imported ones, and each name is imported once, even if several headers declare it. Names from C never clash with the module's own: they live in their namespace. A module of your own named `c` (or the `as` name) is an error.
* **What is skipped, for now.** These functions are left out. They are not an error, and the reason is recorded:

  | Skipped | Reason |
  |---|---|
  | Structs with function-pointer fields | Pass the function as a callback parameter instead |
  | `long double` | No Mimic type |
  | `static inline` functions | No symbol to link |
  | Reserved `_names` | |

* **Caching.** Results are cached per header, target and modification time in `~/.mimic/cache/cimport`, so only the first build pays the roughly 1 s that Clang takes.
* **Errors.** A header that cannot be read is error E0805, with Clang's message.

### Callbacks: Mimic functions passed to C

A C parameter of function-pointer type takes any Mimic function value: a named function, a lambda, or a closure.

```c
// cb.h
typedef double (*real_fn)(double);
double integrate(real_fn f, double a, double b, int n);
void count_up(int n, void (*visit)(int i, void *ud), void *ud);
```

```mimic
trusted extern "C" include "cb.h"

fn square(x: f64) -> f64 { x × x }

c::integrate(square, 0.0, 3.0, 1000)            // a named function
let k = 10
c::integrate(x => x + k, 0.0, 1.0, 10)          // a closure
c::count_up(3, (i, ud) => print("visit {i}"), 0)
```

**How it works.** For each such function `mimic` generates a C *trampoline*: a function with the callback's exact signature that converts the C arguments to Mimic values, calls the Mimic function, and converts the result back. Clang compiles it for the target.

**How values cross:**

| Direction | C type | Mimic value |
|---|---|---|
| Argument | Integers and `enum`s | `i64` |
| Argument | Floating point | `f64` |
| Argument | `char *` | `str` |
| Argument | Any other pointer | `cptr` address |
| Result | Number | Converted back to the C type |
| Result | Pointer | Converted back to a pointer, except `char *` |

**Safety.** The C function keeps its own name and `unsafe` rule, so callbacks work in untrusted imports too.

**Limits:**
* Callbacks must be called while the C function runs, on its thread: comparators, integrators, iterators, `sqlite3_exec`. Nested callbacks are supported.
* A C library that keeps a callback for later (`pthread_create`, `signal`, `atexit`) needs the function value kept alive. That is not supported yet.

Output printed by Mimic is buffered when it does not go to a terminal. Before a C call that can replace or end the process (`exec…`, `fork`, `vfork`, `_exit`, `abort`, `system`, `popen`, `posix_spawn…`), the compiler writes it out first, so nothing printed before it is lost. For any other C function that writes to the same file descriptor, call `io::flush()` first.

### Varargs

Variadic C functions (`printf`, `snprintf`, `open`) are imported, and can be declared by hand with `...`:

```mimic
extern "C" {
    fn snprintf(buf: ptr[u8], n: usize, fmt: cstr, ...) -> i32
}

unsafe { c::printf("%s has %lld cores, pi ~ %.3f\n", "mimic", 12, 3.14159) }
```

The extra arguments get C's default promotions:

| Mimic | Passed to C as | Format |
|---|---|---|
| Integers (64-bit) | `long long` | `%lld` |
| `f64` | `double` | `%f` |
| `bool` | `int` | `%d` |
| `str` | `char *` | `%s` |
| Arrays | a pointer to their data | |

As in C, the format must match the argument. `%d` for a Mimic integer may *appear* to work on arm64 and x86-64, where variadic arguments travel in registers, but it reads the wrong bytes on wasm32 and on other platforms. Use `%lld`.

### Structs by value

In a `trusted` import, every C struct that functions pass or return by value becomes a Mimic record, and those functions take and return records:

```c
// geo.h
struct vec2 { double x, y; };
typedef struct { int w; int h; } size2;
typedef struct rect { struct vec2 origin; size2 size; unsigned char flags; } rect_t;
struct vec2 vadd(struct vec2 a, struct vec2 b);
rect_t mkrect(double x, double y, int w, int h);
```

```mimic
trusted extern "C" include "geo.h"

fn main() {
    print(c::vadd(c::Vec2 { x: 3.0, y: 4.0 }, c::Vec2 { x: 1.0, y: 1.0 }))  // Vec2 { x: 4.0, y: 5.0 }
    let r = c::mkrect(1.5, 2.5, 640, 480)
    print(r.size.w * r.size.h)                                    // 307200
}
```

**How the names work:**
* Struct names become Mimic type names: `vec2` → `Vec2`, `size2` → `Size2`, `rect` → `Rect`.
* Fields keep their C names.
* Integer fields are `i64`, floating-point fields `f64`, `_Bool` fields `bool`, and pointer fields hold a `cptr` address.

**How a call works:**
* `mimic` generates a small C wrapper for each such function. The wrapper takes and returns plain numbers, and calls the real function with real structs.
* The Clang inside `mimic` compiles the wrapper for the target. So each platform's rules for passing structs (registers, stack, hidden return pointers) are applied by Clang itself.
* A generated Mimic function with the C function's name packs and unpacks the records. It has been tested natively, under WASI, and under Rosetta on x86-64. Linking has been checked for aarch64, x86, riscv64 and arm Linux.

**Why only in `trusted` imports:** the generated Mimic function hides the `unsafe` C call. In an untrusted import, these functions are not generated.

**Arrays in structs.** A field such as `char data[8]` or `cc_t c_cc[NCCS]` is a list in the record: `[i64]` (or `[f64]` for floating-point elements).

**Records with fields left out.** `c::Termios {}` is a record of zeros, like `struct termios t = {0};` in C, and `c::Buf { len: 2 }` sets only `len`. This works for every C struct the code names, whether or not a function passes it.

**Structs in a hand-written block.** A struct can be declared in an `extern "C"` block, with the functions that use it, without importing (and trusting) a whole header:

```mimic
extern "C" {
    struct pollfd { fd: i32, events: i16, revents: i16 }
    fn poll(fds: ptr[pollfd], n: u64, timeout: i32) -> i32
}

let (ready, back) = unsafe { c::poll(c::Pollfd { fd: 0, events: 1 }, 1, 200) }
```

The block is made into a small C header of those declarations and imported like a trusted one: the struct is the record `c::Pollfd`, and its functions take and give records by the rules above. Only what the block declares comes in, so `mimic audit` has nothing to warn about (S06 warns about trusting every function of a header). Fields take C types: `i8` … `u64`, `f32`, `f64`, `bool`, `c_char`, `cstr`, `cptr`, `ptr[T]` and the block's other structs.

**Structs through pointers.** When a struct holds only numbers and arrays of numbers (no pointers), a pointer to it crosses as the record itself:
* `const struct box *` (C only reads it): pass a record; it is copied in.
* `struct box *` (C may write it): pass a record; it is copied in, and the function returns it again, as C left it. With a result of its own, the function returns both, as a tuple.

```mimic
trusted extern "C" include "termios.h"

let (rc, t) = c::tcgetattr(0, c::Termios {})        // C fills t
let raw = c::cfmakeraw(t)                           // in and out
c::tcsetattr(0, c::TCSANOW, raw)                    // const: in only
```

Structs that contain pointers (`FILE`, most library handles) stay opaque `cptr` handles, as before. A struct passed through `...` (varargs, such as `ioctl`) cannot be a record; use `term::size()` for the terminal size.

**Unions.** A C union is a record with one field per member: `c::Num { f: 2.5 }`. Coming from C, every member is filled in (each reads the same memory). Going to C, the members that are not zero are written, so the one you set is the one C sees, and a union that came from C goes back as it was. Unions work by value, inside structs and through pointers.

**Reading memory C returns.** Declare the copy you need with an array destination; C then writes straight into a Mimic array:

```mimic
extern "C" {
    fn memcpy(dst: ptr[u8], src: cptr, n: usize) -> cptr
}

let mut buf = bytes::from([0 0 0 0])
unsafe { c::memcpy(buf, address, 4) }        // buf now holds the 4 bytes at `address`
```

**ABI conformance.** `tests/abi` passes struct shapes whose rules differ between platforms. It covers:
* a 1-byte struct;
* float and double HFAs, which go in vector registers on arm64;
* int+double, which x86-64 classifies separately;
* a 64-byte struct, which goes in memory;
* padded and nested structs;
* ten struct arguments, which spill to the stack.

The test checks every value on native arm64, Mac Catalyst, x86-64 (under Rosetta) and WebAssembly, and links the program for six Linux ABIs.

### Example: SQLite with no binding code

```mimic
extern "C" include "sqlite3.h"            // mim.mim: ffi { link = ["sqlite3"] }

fn main() {
    let mut db_out = [0]                  // sqlite3 **: C writes the handle here
    unsafe { c::sqlite3_open(":memory:", db_out) }
    let db = db_out[0]                    // a cptr
    let mut stmt_out = [0]
    let mut tail = [0]
    unsafe { c::sqlite3_prepare_v2(db, "select 'mimic', 40 + 2", ¯1, stmt_out, tail) }
    let stmt = stmt_out[0]
    unsafe { c::sqlite3_step(stmt) }
    print(unsafe { c::sqlite3_column_text(stmt, 0) })   // mimic
    print(unsafe { c::sqlite3_column_int64(stmt, 1) })  // 42
}
```

Out-parameters (`T **`) use 64-bit array elements. They work on every 64-bit target, and on little-endian 32-bit targets.

## Calling Mimic from C

A function declared `extern "C" fn` is a normal Mimic function that is also exported to C under its plain name, with C types and the C calling convention:

```mimic
module lib

pub extern "C" fn mm_hypot(a: f64, b: f64) -> f64 { c::sqrt(a * a + b * b) }
pub extern "C" fn mm_sum_to(n: i64) -> i64 { ⍳ n ▷ +/ }          // parallel inside
pub extern "C" fn mm_greet(name: cstr) -> cstr { "hello, {name}" }
```

Build it and write the header:

```sh
mimic build --emit-header        # target/release/libmm.a + target/release/mm.h
```

```c
#include "mm.h"   // double mm_hypot(double a, double b); char * mm_greet(const char * name); …
int main(void) {
    printf("%.1f\n", mm_hypot(3, 4));
    char *g = mm_greet("C"); puts(g); free(g);   // strings returned to C are malloc'd copies
}
```

```sh
mimic cc main.c -Itarget/release target/release/libmm.a -o main
```

On Linux with glibc, add `-lm -lpthread` when the system C compiler links: the runtime uses the maths library and threads, which glibc keeps in separate libraries.

**A shared library.** `--shared` builds a library that other programs load at run time, in any language that can call C (Python's `ctypes`, C#, Go, Rust, …):

```sh
mimic build --shared --emit-header
# macOS:   target/release/libmm.dylib     (install name @rpath/libmm.dylib)
# Linux:   target/release/libmm.so
# Windows: target/release/mm.dll + libmm.dll.a (the import library to link against)
```

```sh
mimic cc main.c -Itarget/release target/release/libmm.dylib -Wl,-rpath,target/release -o main
```

Only the `extern "C" fn`s are exported; the runtime inside stays private, and starts itself on the first call, as in a static library. `--target` picks another system (`--target x86_64-windows` builds a DLL from macOS or Linux). Static Linux targets (`*-linux-musl`) and WebAssembly have no shared libraries.

**What the exported signature may use:**
* Parameters and the result use C types: integers, `f32`/`f64`, `bool`, `c_char`, `cstr` (a string, copied in) and `cptr`.
* Arrays cannot be received from C yet.

**How C sees it:**
* Mimic's runtime starts itself on the first call, from any thread, so the C program needs no setup. The work inside still runs on all cores.
* The header maps the types to C: `int64_t`, `double`, `bool`, `const char *`, `char *` (returned strings, which the caller frees), and `void *` (for `cptr`).

## C sources in a project

```mimic
// mim.mim
ffi {
    sources = ["c/vec.c", "vendor/sqlite3.c"]
    include = ["c", "vendor"]
    cflags = ["-DSQLITE_OMIT_LOAD_EXTENSION"]
}
```

* **How they are built.** The C files are compiled by the Clang inside `mimic`, for the target and profile being built:
  * `-O2` for release builds and `-O0` for debug builds, both with debug info;
  * the project root and `include` directories are on the include path;
  * then the files are linked into the program, or added to `lib<name>.a` for libraries.
* **Cross-compiling.** The same project cross-compiles with no change. The C files are built for the target, against its C library.
* **Rebuilding.** An object is rebuilt when its source is newer, or when the flags or target change.

Together with header import, vendoring a C library is two lines: add its `.c` files to `sources`, then `include "its_header.h"`.

## Planned work (Phase B of the roadmap)

* **B2:** done: array fields, structs through pointers, unions.
* **B4 (rest):** callbacks that C keeps after the call returns (`pthread_create`, `signal`).
* **B5 (rest):** C memory adopted by Mimic (arrays over C buffers), reading through pointers, and stricter `unsafe` rules for `cptr`.
* **B6 (rest):** receiving arrays from C (`ptr[T]` with a length), shared libraries (`.so`/`.dylib`/`.dll`).
* **B8 (rest):** run the ABI suite on Linux and Windows machines (CI), and add unions.

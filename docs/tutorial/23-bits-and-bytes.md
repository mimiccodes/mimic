---
title: Bits and bytes
description: Bit syntax, ⟪…⟫ or <<…>>: bytes built from their fields and taken apart in a match, a let or an if let, with widths in bits, big- and little-endian numbers, lengths read from the data, and records whose sized fields are stored as raw numbers.
order: 23
---

# Bits and bytes

Network packets and file formats are bytes laid out field by field: four bits of a version, four of a length, sixteen of a total, then the addresses. Bit syntax writes that layout once, and the same form builds the bytes and takes them apart.

A binary is written between `⟪` and `⟫` (type them as `\(` and `\)`), or between `<<` and `>>`. Each segment is a value and its kind, `value: kind`: a width in bits, a type such as `u16`, `bytes(n)`, or `bytes` for the rest. A segment without a kind is one byte.

```mimic run
module main

fn main() {
    let total = 1500
    let h = ⟪4: 4, 5: 4, 0, total: 16, "hi"⟫
    print(h)
    match h {
        ⟪4: 4, ihl: 4, _: 8, length: 16, rest: bytes⟫ => print("IPv4, header {ihl * 4} bytes, total {length}, then {rest}")
        _ => print("not IPv4")
    }
}
```

```output
[69 0 5 220 104 105]
IPv4, header 20 bytes, total 1500, then [104 105]
```

Segments are packed bit after bit, most significant first, which is how the Internet's headers and most file formats are written. The whole is a whole number of bytes, and a `bytes` segment starts on a byte.

## Building

Built, each value is any expression, and it must fit its segment: `⟪300⟫` stops the program (`a u8 segment cannot hold 300`). Mask to keep the low bits (`n & 0xFF`). A signed segment, `i4` or `i16`, keeps the value's two's complement bits. `u16le`, `u32le` and the others are little-endian, whole bytes that start on a byte, and `f32`, `f64` store a float's bits.

```mimic run
module main

fn main() {
    print(⟪-1: i4, 9: 4, 0x1234: u16, 0x1234: u16le⟫)
    print(⟪1.5: f32⟫)
    let body: [u8] = [1 2 3]
    print(⟪(≢ body): u16, body: bytes⟫)
}
```

```output
[249 18 52 52 18]
[63 192 0 0]
[0 3 1 2 3]
```

## Matching

In a pattern, each value is a name to bind, `_` to skip, or a number or a text that the bytes must hold. Each name is bound as the smallest sized type that holds its width: `ihl: 4` is a `u8`, `13` bits a `u16`, `i12` an `i16`. A `bytes` segment binds a `[u8]`. A length can use the names before it:

```mimic run
module main

// a chunk: its length, its type, its data, and what follows
fn chunk(d: [u8]) -> str {
    match d {
        ⟪size: u32, "IHDR", w: u32, h: u32, _: bytes(size - 8), rest: bytes⟫ => "header {w}×{h}, {≢ rest} bytes after"
        ⟪size: u32, kind: bytes(4), data: bytes(size), _: bytes⟫ => "a chunk of {≢ data} bytes"
        _ => "not a chunk"
    }
}

fn main() {
    print(chunk(⟪8: u32, "IHDR", 640: u32, 480: u32⟫))
    print(chunk(⟪2: u32, "tEXt", 7, 7, 0, 0⟫))
    print(chunk([0 0 0 9]))
}
```

```output
header 640×480, 0 bytes after
a chunk of 2 bytes
not a chunk
```

A name keeps the type it is bound as, and arithmetic on a sized type wraps within it (as the [Numbers](22-numbers.md) chapter shows): a port bound as a `u16` times 3 wraps at 65,536, and a sequence number bound as a `u32` plus 1 wraps at 2^32, as TCP's do. To compute past the type, widen it first: a value goes where a wider type is declared as it is.

```mimic
⟪sport: u16, dport: u16, seq: u32, _: bytes⟫ => {
    let p: i64 = sport              // widened: no wrap below
    p * 3 + seq                     // a u32 next to an i64: an i64
}
```

A pattern without `bytes` at its end matches exactly that many bytes. When the bytes do not match, a `match` goes on to its next arm, so a `match` on bytes ends with `_`. A `let` can take bytes apart too. With `else`, its block runs when they do not match, and it must leave: it ends with `return`, `break` or `panic(…)`. Without `else`, the program stops and says what it expected and what it found:

```mimic
let ⟪magic: u32, version: u16, _: bytes⟫ = header else { return Err("too short") }
let ⟪137, "PNG", 13, 10, 26, 10, body: bytes⟫ = file   // stops on anything else
```

The length is checked once for every segment at a fixed place, and once more after each `bytes(n)`, never field by field. Each field is a few byte reads shifted and masked, which the compiler joins into word loads.

A `bytes` segment, and a slice `b[lo ‥ hi]` of bytes, bound to a name is never copied while it is only read: measured and indexed (`≢ body`, `body[i]`), sliced again, matched by another bit pattern, walked by `for`, or passed to a function that only reads its bytes. The compiler reads the bytes where they are, each index checked against the slice's own length; a function that only reads its `[u8]` parameter gets a second version taking the list, an offset and a length, so a function walking chunks that calls itself with `rest` never copies `rest`, however deep it goes. Read whole (`+/ body`, `hash::crc32(body)`, a function that keeps the bytes), it is copied there, once; kept in a record or a list, or returned, it is copied.

A record whose fields are whole numbers or floats is a segment kind too: its fields in the order they are declared, at their types' widths.

```mimic
type Ipv4 = { version: u4, ihl: u4, tos: u8, total: u16, id: u16, flags: u3, frag: u13, ttl: u8, proto: u8, sum: u16, src: u32, dst: u32 }

let packet = ⟪header: Ipv4, body: bytes⟫          // built from the record's fields
let ⟪h: Ipv4, rest: bytes⟫ = packet               // matched into one
```

## Writing `<<` and `>>`

`<<` and `>>` are also the shift operators. `<<` starts a binary only where an expression or a pattern starts: after `=`, `(`, `,`, `=>`, `{`, an operator or a keyword, or at the start of a line. After a value it shifts, and `(<<)` is the shift as a function. Inside a binary written `<<…>>`, a `>>` ends it, so a shift there goes in parentheses: `<<(x >> 4): 4, x: 4>>`. In a list written out, separate binaries with commas, `[a, <<b: 8>>]`. Written with `⟪…⟫`, none of this applies, and `mimic fmt --glyphs` writes them so.

## Records of sized numbers

A record's fields of sized types (`u8` … `u64`, `i8` … `i32`) are stored in the record as raw numbers, as `i64`, `f64` and `bool` fields are, with no box of their own, so a record of header fields is as compact to read and update as one of `i64`s. A value given to such a field is checked to fit it.

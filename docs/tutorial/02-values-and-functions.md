---
title: Values and functions
description: Numbers, booleans, strings, let bindings, functions and if.
order: 2
---

# Values and functions

## Numbers, booleans and text

```mimic run
module main

fn main() {
    print(7 + 2 * 3)        // 13: the usual precedence
    print(7 / 2)            // 3.5: `/` always gives a float
    print(7 div 2)          // 3: integer division (rounds down)
    print(¯7 div 2)         // -4: ¯ is a negative sign on a literal
    print(7 % 3)            // 1
    print(0xFF + 0b101)     // hex and binary literals
    print(1_000_000)        // underscores for readability
    print(3 > 2 and 2 > 1)  // and, or, not
    print("tea" + " time")  // + joins strings
}
```

```output
13
3.5
3
-4
1
260
1000000
true
tea time
```

Integers are 64-bit `i64`, floats are `f64` and truth values are `bool`. Text is `str`.

A long expression may go on over several lines: a line ending with an operator (`or`, `+`, `==`…) continues on the next, and so does a line followed by one starting with `and` or `or`:

```mimic run
module main

fn main() {
    let year = 2024
    let leap = year % 4 == 0 and year % 100 != 0
        or year % 400 == 0
    print(leap)
}
```

```output
true
```

`and` and `or` look at their right side only when it decides the answer, as in C and Rust: `len(xs) > 0 and xs[0] == "x"` never reads `xs[0]` of an empty list. On lists of truth values they work element by element. A `let` read only there is computed only then too, when its value has no effects (no printing, files or programs): with `let first = xs[0]` before it, `len(xs) > 0 and first == "x"` is just as safe, and `all(rows ¨ ok) and all(columns ¨ ok)` builds no `columns` once a row fails.

## Let bindings

`let` gives a value a name. Bindings are **immutable**:

```mimic run
module main

fn main() {
    let width = 4
    let height = 3
    let mut area = width * height    // `mut` allows reassignment
    area = area + 1
    print(area)
}
```

```output
13
```

Mimic has no shadowing: you cannot declare the same name twice in one function. To change a value, ask for it explicitly with `let mut`. A variable may share its name with a function of the module, though: `let steps = steps(3)` calls the function `steps` and names its result `steps`, and from there on `steps` is the variable.

`area += 1` is a shorter `area = area + 1`; `-=`, `×=` and `÷=` work the same way.

A value the whole module shares is a constant, written at the top level with `const` (glyph `≝`). It is worked out once and its name can be used anywhere an expression can:

```mimic run
module main

const width: f64 = 80.0
const height = 24
const area: f64 = width * height

fn main() {
    print(area)
    print(width / 2.0)
}
```

```output
1920.0
40.0
```

A constant's value can use other constants and pure functions, but nothing with effects (no printing, files or random numbers): that is a function's job.

## Functions

```mimic run
module main

fn main() {
    print(square(9))
    print(hypot(3.0, 4.0))
    print(greet("Ada"))
}

fn square(x: i64) -> i64 { x * x }

// the last expression is the result; `return` is only for leaving early
fn hypot(a: f64, b: f64) -> f64 {
    let s = a * a + b * b
    math::sqrt(s)
}

fn greet(name: str) -> str { "hello, {name}!" }
```

```output
81
5.0
hello, Ada!
```

Notes:
* **Annotations are optional.** Parameter and return types document intent and are checked, but you can leave them out. Mimic infers types and compiles a specialized copy of each function for every combination of argument types it is called with.
* **`{…}` inside a string** inserts any expression: `"{name}"`, `"{a + b}"`.
* **Math.** `math::sqrt` comes from the standard `math` module, along with `math::sin`, `math::pow`, `math::pi()` and the rest; on whole numbers it has `math::gcd`, `math::powmod`, `math::is_prime`, `math::primes` and `math::totient` ([reference](../std.md)).

## Named and default arguments

```mimic run
module main

fn main() {
    print(label("title"))
    print(label("title", size: 24))
    print(label(size: 9, text: "note"))
}

fn label(text: str, size: i64 = 16) -> str { "{text}@{size}" }
```

```output
title@16
title@24
note@9
```

## if is an expression

`if` produces a value, so it can sit anywhere an expression can:

```mimic run
module main

fn main() {
    print(sign(-5))
    print(sign(0))
    let kind = if 10 % 2 == 0 { "even" } else { "odd" }
    print(kind)
}

fn sign(n: i64) -> str {
    if n < 0 {
        "negative"
    } else if n == 0 {
        "zero"
    } else {
        "positive"
    }
}
```

```output
negative
zero
even
```

## Tuples

Group a few values without declaring a type:

```mimic run
module main

fn main() {
    let (q, r) = divmod(17, 5)
    print(q)
    print(r)
    print(divmod(9, 4))
}

fn divmod(a: i64, b: i64) { (a div b, a % b) }
```

```output
3
2
(2, 1)
```

A tuple can also be taken apart into `mut` variables that already exist, and a tuple type can have a name:

```mimic run
module main

type Step = (i64, i64)

fn next(t: i64) -> Step { (t + 1, t * t) }

fn main() {
    let mut t = 1
    let mut sq = 0
    for i in 0 ‥ 3 {
        (t, sq) = next(t)
    }
    print("{t} {sq}")
    (q, r) ← (17 div 5, 17 % 5)    // `←` binds, as `let (q, r) = …`
    print(q + r)
}
```

```output
4 9
5
```

## Durations and angles

Time literals are integers in nanoseconds, so arithmetic on them just works:

```mimic run
module main

fn main() {
    let timeout = 1.5min
    print(timeout div 1s)      // 90 seconds
    print(250ms + 1s)
}
```

```output
90
1250000000
```

An angle written with `deg` is a float in radians, the unit `math::sin` and its kin take:

```mimic run
module main

fn main() {
    print(math::sin(30deg) * 2.0 ▷ math::round)
    print(180deg == math::pi())
}
```

```output
1.0
true
```

Next: [arrays and glyphs](03-arrays-and-glyphs.md).

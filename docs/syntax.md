# Mimic syntax

Every primitive and every piece of syntax has a **glyph** and a **word**, and the two can be mixed freely. The lexer turns both into the same tokens, so these lines are identical programs:

```mimic
print(⍳ 10 ⌽ ↑ 3 ▷ +/)
print(iota 10 |> reverse |> take(3) |> sum)
```

Run `mimic glyphs` for the live table. To type glyphs on an ASCII keyboard, use backslash digraphs: `\i` → `⍳`, `\>` → `▷`, and so on.

## Files and modules

* **Header.** The first line of every `.mim` file is `module <name>` or `§ <name>`. Prefix it with `pub` to export the module from a library.
* **Contents.** A file can hold more modules. Nested modules use braces: `module inner { … }`.
* **Paths:**
  * `project::module::item`, e.g. `ai::speech::get_mic`.
  * Modules of the same project can be named directly (`speech::get_mic`).
  * `self::` and `super::` work too.
* **Libraries.** A library's public API is its `module lib`. The items in it are reachable as `libname::item`.
* **Imports.** Dependencies declared in `mim.mim` are usable from every file without an import. `use a::b::c` and `use a::b as x` are optional conveniences. Wildcard imports do not exist.

### Tests

`test "name" { … }` declares a test, next to the code it tests or in `src/test.mim`. Inside one, `expect(condition)` checks a condition; when `expect(a == b)` (or `!=`, `<`, `<=`, `>`, `>=`) fails, both sides are shown, and the test goes on so that one run shows every failure. `mimic test` runs the tests; builds never include them. A test can use the private items of its module. `test` is a keyword only before a test's name, so a variable can still be called `test`.

```mimic
fn square(x: i64) -> i64 { x * x }

test "square" {
    expect(square(3) == 9)
    expect(⍳ 4 ¨ square ▷ +/ == 14)
}
```

**Property tests** take parameters after `for`: the body runs for 100 generated inputs (`i64`, `f64`, `bool`, `str`, and lists of them), the same ones on every run. When one fails, its inputs are shrunk, one parameter at a time, to the smallest that still fails, and the failure shows that case.

```mimic
test "sorting keeps the length" for xs: [i64] {
    expect(≢ sort(xs) == ≢ xs)
}
```

An example in a comment is a test too: a `// > expression` line, then the value `print` would show on the next comment line.

### Contracts

`requires` and `ensures` lines between a function's signature and its body state what it needs and what it promises; in `ensures`, `result` is the value returned. Debug builds and tests check them on every call (also when the body leaves with `return`) and stop with the condition, the function and the line when one is broken; release builds leave them out, at no cost. They are part of the signature that hovers, `mimic doc` and `mimic man` show. `requires` and `ensures` are keywords only in that place.

```mimic
fn isqrt(n: i64) -> i64
    requires n >= 0
    ensures result * result <= n and (result + 1) * (result + 1) > n
{
    if n < 2 { return n }
    let r = isqrt(n div 4) * 2
    if (r + 1) * (r + 1) <= n { r + 1 } else { r }
}
```

### Visibility and mutability

* **Everything is private** except `fn main` inside `module main`. Mark items `pub` to export them.
  * Private items are visible inside their own module and its sub-modules.
  * Items in other packages must be `pub`.
* **Every binding is immutable.** `let mut x = …` (or `mut x ← …`) opts in to mutation. Parameters are always immutable.
* **No shadowing.** You cannot re-declare a name in the same function. A nested module cannot redefine a function of an enclosing module. A variable (a `let`, a parameter, a lambda's or a pattern's name) may take the name of a function of its module: where the variable is in scope its name is the variable (`let steps = steps(3)` calls the function, then names the result); the function is still reached by its path (`self::steps`).

## Statements

| Word form | Glyph form | Meaning |
|---|---|---|
| `let x = e` | `x ← e` | immutable binding |
| `let x: T = e` | `x: T ← e` | a binding with its type |
| `let (a, b) = e` | `(a, b) ← e` | a tuple taken apart (`_` skips an element) |
| `let mut x = e` | `mut x ← e` | mutable binding (`mut x: T ← e`) |
| `x = e` | `x ↩ e` | reassign (`mut` only) |
| `(t, x) = e` | `(t, x) ↩ e` | a tuple's elements assigned to `mut` variables or places in them, in order (`(s.x, xs[i]) = f(s)`; `_` skips one, a tuple of places takes a tuple apart again) |
| `xs[i] = v` | `xs[i] ↩ v` | copy-on-write element store |
| `g[r][c] = v`, `s.pos.x = v` | `g[r][c] ↩ v` | a place inside a `mut` variable's lists and records (`s.items[i].done = true`); each level written in place unless shared |
| `x += e` | `x +↩ e` | `x = x + e`; also `-=` `×=` `÷=` (`-↩` `×↩` `÷↩`, ASCII `*=` `/=`), on any place an `=` can assign (an index computed once) |
| `return e` | | early return |
| `for x in a ‥ b { … }`, `for x in xs { … }` | `∀ x in … { … }` | a loop over a range (`b` left out) or a list's elements |
| `while cond { … }` | `⟳ cond { … }` | a loop while `cond` holds |
| `break` | `↯` | leaves the innermost loop (E0216 outside one, or inside a lambda) |
| `const name: T = e` | `≝ name: T = e` | a module-level constant (`pub` too): one value, worked out once, its name usable wherever an expression is; its value must have no effects (E0606) |

A loop's body may reassign only its function's `let mut` variables; loops are sequential (parallel work is `¨` and the array primitives). `for` is a `while` over a hidden counter: the range's bounds, or the list and its length, are taken once, before the loop. Each bound is a whole expression: `for j in 1 ‥ n + 1` counts up to `n + 1` (as an expression, `1 ‥ n + 1` is `(1 ‥ n) + 1`, the range binding tighter; in a `for`, parentheses keep that meaning).

Statements end at a newline or `;`. A block's last expression is its value. An expression goes on to the next line when its line ends with a binary operator (`a or`, `n +`, `x ==`), when the next line starts with `and`/`or` (`∧`/`∨`), or when the next line starts with `▷`/`|>` (a pipeline). A line starting with `-` is a statement of its own (`-1` on the next line is not a subtraction), and inside parentheses lines always go on.

## Expressions, loosest to tightest

| Level | Forms |
|---|---|
| pipeline | `a ▷ f`, `a ▷ f(b)` = `f(a, b)`, `a ▷ ↑ 3`, `a ▷ (x ⇒ …)` |
| or / and | `∨` `or`, `∧` `and` (elementwise) |
| compare | `==` `≠`/`!=` `<` `≤`/`<=` `>` `≥`/`>=` (not chainable: `a < b < c` is E0210; comparisons in parentheses are values, `(a > y) ≠ (b > y)`) |
| bitwise or | `\|` |
| bitwise xor | `^` |
| bitwise and | `&` |
| shift | `<<` `>>` (arithmetic) `>>>` (logical) |
| additive | `+` `-` |
| multiplicative | `×`/`*` `÷`/`/` (always f64) `div`/`⫽` (floored integer division) `%` (floored mod) |
| unary | `-x`, `¬x`/`not x`, `~x` (bitwise complement) |
| **train** | postfix monadic prims `xs ⌽`, infix dyadic prims `xs ↑ 3`, `xs ¨ f` |
| prefix | `⍳ 10`, `⌽ ⍳ 5`, call form `take(xs, 3)` |
| postfix | `f(x)`, `xs[i]` (no space before `(` / `[`) |
| primary | `1` `¯2` `2.5` `"s"` `true` `[1 2 3]` `(e)` `if` `{ }` `unsafe { }` `x ⇒ e` |

**Trains read left to right.** `⍳ 10 ⌽ ↑ 3 +/` means "iota 10, reversed, take 3, sum", which is 24. A prefix primitive binds to the next operand only, so `⍳ 5 + 1` is `(⍳ 5) + 1`. Where an operand starts (after a glyph), `-` is its sign: `xs ↓ -1` drops the last element, `⌽ -xs` reverses the negated list, as `xs ↓ ¯1` and `⌽ (-xs)`. After a pipeline stage, reading continues left to right: `xs ▷ +/ ÷ 2` is `(sum xs) ÷ 2`.

**Literals.** `⍬` (digraph `\z`) is an empty list of `i64`, and `⍬[f64]`, `⍬[str]`, `⍬[Point]` an empty list of that element type. A bare `[]` has no element type of its own and takes one from where it is used; where nothing gives it one (a loop's first state, a list grown from it), it is a list of unknown type, read the slow, generic way, so write `⍬` or `⍬[T]` there. `` `a` `` is a character's code, a number (97), as `char_code("a")` gives, with the escapes `` `\n` ``, `` `\t` ``, `` `\`` ``, `` `\x1b` `` and `` `\u{e9}` ``. Work on bytes compares and computes with it, `` c >= `a` and c <= `z` ``, with no one-letter string made. Indexing a text, `w[i]`, gives its byte `i` (a `char`); compared with a text literal of one ASCII character, `w[i] == "("`, it is a byte test giving one truth value, and with an empty, longer or multi-byte literal (`"é"`) an error when checking (E0412). Inside `[ ]`, elements are separated by spaces or commas. A `-` with a space before it and a digit right after starts a negative element, so `[256 -1 255]` is three numbers; `[a - 1]` and `[a-1]` subtract, as does `xs[n -1]` (an index, not a list) and anything in parentheses inside the list. `¯3` is a negative number everywhere.

**Integer literals** can be written in hexadecimal `0xFF`, binary `0b1010` or octal `0o17`, with `_` separators anywhere: `1_000_000`, `0xFFFF_0000`. A hex/binary/octal literal may use all 64 bits, so `0xFFFF_FFFF_FFFF_FFFF` is `-1`.

**Bitwise operators** work on integers, elementwise on arrays, and in fused kernels, nets and `¨` like every other operator:
* **Where they bind.** They bind tighter than comparisons, unlike C, so `x & mask == 0` means `(x & mask) == 0`. They bind looser than `+` and `*`, so `1 + 2 << 3` is `24`.
* **Shifts.** `>>` is arithmetic and keeps the sign: `¯16 >> 2` is `-4`. `>>>` is logical and fills with zeros. A shift amount uses its low 6 bits, exactly as the hardware does, so every shift is a single instruction and `x << 64` is `x`.
* **Bools.** `& | ^ ~` also work on bools, without short-circuiting, which is handy for masks: `(xs > 2) & (xs < 6)`. `and` and `or` short-circuit on single truth values (the right side runs only when it decides) and work element by element on lists. A pure `let` (no effects) read once, on the right of an `and` / `or` (through operators, calls and indexing), is computed there, only when that side runs.
* **Floats and text** are a compile error (E0407).

**Loops are words.** Mimic has no loop statements. These words, and recursion, replace them:

```mimic
prices ▷ gather(+)                         // combine: 31   (∕ glyph, `\g`)
prices ▷ trail(+)                          // running totals (⍀ glyph, `\t`)
1 ▷ evolve(10, x => x × 2)                 // apply 10 times: 1024 (⍣)
1.0 ▷ settle(newton, x => ∣(x × x - 2) < 1e-12)   // until done (⍥)
arms (lo = 0, hi = 1000000) {              // divide and conquer (⋔), in parallel
    if hi - lo < 1000 { lo ‥ hi ▷ gather(+) }
    else {
        let mid = (lo + hi) div 2
        arm(lo, mid) + arm(mid, hi)
    }
}
```

**How each word works:**
* **`gather` and `trail`** combine with any two-argument function. When the function is pure they run in parallel, so it must be associative; `gather(+)` and `gather(×)` become the fused `+/` and `×/`.
* **`evolve` and `settle`** step a state. `settle` checks `done` before each step.
* **`arms`** binds its parameters, and `arm(…)` recurses with new values. The body captures outer variables by value.

**Functions are values.** Lambdas, named functions and operators can be stored, passed, returned and called:

```mimic
let k = 10
let add_k = x => x + k                 // a lambda capturing k (by value)
let mul = (a, b) => a * b              // several parameters; `() => …` for none
let area = (w: f64, h: f64) => w * h   // parameters may carry types, checked as a function's
apply(double, 21)                      // a named function as a value
fold(xs, (+), 0)                       // an operator as a value: (+) (*) (==) …
[1 2] ¨ Some                           // a variant constructor as a value: x => Some(x)
fn make_adder(n: i64) { x => x + n }   // returning a closure
make_adder(100)(1)                     // calling a call's result
xs ¨ add_k                             // ¨ with any function value
fn apply(f: fn(i64) -> i64, x: i64) -> i64 { f(x) }   // a function type
```

**How they behave:**
* **Constructors.** A variant with fields, written without parentheses, is the function that builds it: `Typed` means `x => Typed(x)`, and `Moved` (two fields) means `(x, y) => Moved(x, y)`.
* **Purity follows the functions passed in.** A function that calls a function parameter is as pure as the function given to it. `fn twice(f, x) { f(f(x)) }` called with a pure lambda runs in parallel like any pure call. Called with a function that prints, the call counts as printing.
* **Functions kept in data are pure.** A function stored in a record, variant, list or map must have no side effects (error E0605), so code that takes it out may call it freely.
* **Standard functions are values too.** `xs ¨ math::sqrt` passes the function itself, the same as `xs ¨ (x => math::sqrt(x))`. C functions must be wrapped in a Mimic function first.
* **Arity is checked.** Passing a function, lambda or constructor that takes the wrong number of arguments for a parameter's function type is a compile-time error.
* **Capture.** Lambdas capture the variables they use, by value, when they are created. Values are immutable, so a closure always sees the value it was created with.
* **No mutation.** A lambda may not modify a captured variable (error E0603).
* **Types.** A function type `fn(i64) -> i64` is checked as "a function" when the program runs.
* **Parallelism.** `¨` runs a function value on all cores when the function is pure, which the compiler records when it creates the value.
* **Speed.** Lambdas that capture nothing and are called on the spot, or passed to `¨`, compile to direct typed calls. Calls through function values work on boxed values; typed fast paths for them are part of the performance phase.

## Primitives (M1)

| Glyph | Word | Arity | Meaning |
|---|---|---|---|
| `⍳` | `iota` | 1 | `⍳ n` → `[0 … n-1]` |
| `⍴` | `shape` | 1 | shape (`[]` for scalars) |
| `⌽` | `reverse` | 1 | reverse |
| `+/` | `sum` | 1 | sum |
| `×/` | `product` | 1 | product |
| `⌈/` | `maximum` | 1 | maximum |
| `⌊/` | `minimum` | 1 | minimum |
| `∧/` | `all` | 1 | all true (and reduction) |
| `∨/` | `any` | 1 | any true (or reduction) |
| `≢` | `len` | 1 | length |
| `⎕` | `print` | 1 | print with newline |
| `↑` | `take` | 2 | first n (last n if negative) |
| `↓` | `drop` | 2 | drop first n (last n if negative) |
| `⌿` | `keep` | 2 | replicate / filter by mask |
| `¨` | `each` | 2 | map a function over elements |
| `‥` | `range` | 2 | `lo ‥ hi` → `[lo … hi-1]` |
| `⌈` | `max` | 2 | larger of two values (elementwise); `(max)` / `gather(max)` as a function value |
| `⌊` | `min` | 2 | smaller of two values (elementwise) |
| `∣` | `abs` | 1 | absolute value (elementwise) |
| `⥊` | `reshape` | 2 | `xs ⥊ [2 3]` → a 2×3 matrix of the elements of `xs`, repeated to fill |
| `⍉` | `transpose` | 1 | reverse the axes: rows ↔ columns |
| `⊠` | `matmul` | 2 | matrix product; a vector acts as a row (left) or a column (right) |

`⌈` and `⌊` on their own are max and min. Followed by `/` (`⌈/`, `⌊/`), they are the reductions. Likewise `∧` and `∨` are and and or, and `∧/` and `∨/` reduce a list of booleans (the glyph spellings of `all` and `any`). Like `+/`, every reduction folds the last axis: of a matrix made by `⥊`, or a list of rows written out, each row (`[true false true true] ⥊ [2 2] ▷ ∧/` is `[false true]`). Of numbers, `∧/` and `∨/` ask whether they are not 0.

Arithmetic and comparison broadcast a scalar against a vector, and work elementwise on two vectors of equal length.

### The array core (0.4.5)

| Glyph | Word | Digraph | Arity | Meaning |
|---|---|---|---|---|
| `⍋` | `grade_up` | `\+` | 1 | the indices that sort a list ascending, equal elements in order: `xs ⊇ ⍋ xs` is sorted |
| `⍒` | `grade_down` | `\-` | 1 | the same, descending |
| `⍸` | `where` | `\@` | 1 | the indices where a list of truth values is true (`⍸ [○ ● ●]` is `[1 2]`); a count repeats its index |
| `∊` | `in` | `\n` | 2 | `x ∊ ys`: whether `x` occurs in `ys`, for each element when `x` is a list; `ys` may be a text |
| `⊐` | `index_of` | `\l` | 2 | `xs ⊐ ys`: each `y`'s first position in `xs`, or `≢ xs` where it is not there |
| `⊇` | `select_at` | `\j` | 2 | `xs ⊇ is`: the elements at the indices `is` (one index: that element) |
| `⌸` | `group` | `\G` | 2 | `keys ⌸ values`: a map from each key to its values, keys in order of first appearance (`group(keys, values)`); `keys ⌸ values ▷ +/` (`⌈/ ⌊/ ×/`) each key's values reduced, `keys ⌸ 1 ▷ +/` the count of each key |
| `»` | `shift_right` | `\]` | 2 | `xs » n`: moved `n` places right, the zero of its elements (`0`, `0.0`, `○`, `""`) coming in; `xs » (n, fill)` |
| `«` | `shift_left` | `\[` | 2 | `xs « n`: moved `n` places left; `xs « (n, fill)` |
| `⊖` | `rotate` | `\Q` | 2 | `xs ⊖ n`: rotated `n` places left (right when `n < 0`): `[1 2 3] ⊖ 1` is `[2 3 1]` |
| `⊤` | `encode_base` | `\2` | 2 | `radices ⊤ n`: `n` as digits (`[24 60 60] ⊤ 3661` is `[1 1 1]`; a radix of 0 keeps the rest); for each of a list of numbers |
| `⊥` | `decode_base` | `\b` | 2 | `base ⊥ digits`: the number (`2 ⊥ [1 0 1]` is 5, `[24 60 60] ⊥ [1 1 1]` is 3661) |
| `√` | `sqrt` | `\q` | 1 | the square root, an `f64`; elementwise on a list |
| `⍷` | `occurs` | `\h` | 2 | `pat ⍷ xs`: a mask as long as `xs`, true where `pat` starts as a run (`[1 2] ⍷ [1 2 1 2]` is `[● ○ ● ○]`; texts too) |
| `⍤` | `at_rank` | `\J` | 2 | `m ⍤ k`: the cells of rank `k`, a list (`m ⍤ 1 ¨ f`: `f` of each row; `m ⍤ 0`: the numbers; a negative `k` counts down from `m`'s rank) |
| `∘.` | `outer_product` | `\*` | 3 | `xs ∘.f ys`: `f` of every pair, a list of rows, one for each of `xs` (`∘.×`, the multiplication table) |
| `∙` | `inner_product` | `\N` | 4 | `a f∙g b`: `f` folding `g` of pairs: `+∙×` is the dot product of two vectors, the matrix product of two matrices (lists of rows, or made by `⥊`), and a matrix times a vector |
| `↕` | `sliding` | `\8` | 2 | `xs ↕ n`: every run of `n` neighbours, `≢ xs - n + 1` lists (none when `n > ≢ xs`; a text's are texts) |
| `⌺` | `stencil` | `\Z` | 2 | `xs ⌺ (k, f)`: `f` of each element's `k` neighbours, the element in the middle; on a list of rows `f` of its `k×k` neighbours, row by row (`nb[dy × k + dx]`); a read past an edge takes the edge's element; `xs ⌺ (k, f, fill)` reads `fill` there (of the elements' type) |
| `⌹` | `matdiv` | `\4` | 1, 2 | `b ⌹ m`: `x` where `m ⊠ x` is `b` (`b` a vector, or a matrix of right-hand sides); `⌹ m`: the inverse. In `f64`, by elimination with partial pivoting; a singular matrix stops the program |
| `≡` | `deep_equal` | `\3` | 2 | `a ≡ b`: whether `a` and `b` are the same whole value, one truth value: numbers by value, texts, lists (lists of lists too) by length and elements, records, tuples, variants (`Option`, `Result` and the program's own) by kind and fields, maps by their pairs in any order. NaN is `≡` to nothing, itself included. Two values that could never be the same (a list and a text, two record types) are an error when checking |

```mimic
let xs = [30 10 20]
⍋ xs                       // [1 2 0]
xs ⊇ ⍋ xs                  // [10 20 30]
⍸ (xs > 15)                // [0 2]
20 ∊ xs                    // true
[5 10] ∊ xs                // [false true]
xs ⊐ [20 7]                // [2 3]
xs » 1                     // [0 30 10]
xs ⊖ 1                     // [10 20 30]
[24 60 60] ⊤ 3661          // [1 1 1]
2 ⊥ [1 1 0]                // 6
√ [4.0 9.0]                // [2.0 3.0]
[1 2] ∘.× [3 4]            // [[3 4] [6 8]]
[1 2 3] +∙× [4 5 6]        // 32
m +∙× n                    // matrix product (lists of rows, or ⥊ matrices)
dist ⌊∙+ dist              // shortest paths through one more stop
m ⍤ 1 ¨ (row => +/ row)    // each row's sum, m made by ⥊ too
[4.0 8.0] ⌹ m              // x where m +∙× x is [4.0 8.0]
⌹ m                        // the inverse
[1 2] ≡ [1 2]              // true: one truth value
[1 2] ≡ [1 2 3]            // false, where [1 2] == [1 2 3] stops the program
```

How they read:
* **Like every primitive.** They sit in trains, left to right, and bind tighter than arithmetic: `xs ⊇ ⍋ xs` is `xs ⊇ (⍋ xs)`, `xs » 1 + 2` is `(xs » 1) + 2`, and `⍸ xs > 2` is `(⍸ xs) > 2`: write `⍸ (xs > 2)`. The monadic ones go before or after their argument (`⍋ xs`, `xs ⍋`), and each has a call form (`select_at(xs, is)`).
* **`∘.` and `∙` take functions.** `∘.` is one glyph of two characters followed by a function: an operator (`∘.×`), a name (`∘.f`) or a lambda in parentheses. `∙` goes between two functions, `a +∙× b`, `a ⌈∙+ b`. In words: `xs outer_product * ys`, `a + inner_product * b`.
* **`⌹` both ways.** With an argument on its left it solves; alone (`⌹ m`, `m ⌹`), it inverts.
* **`in` is also the word of `for`**: `for x in xs` and `∀ x ∊ xs` are the same loop.
* **Indexing with a list.** `xs[is]` is `xs ⊇ is`, and `xs[a ‥ b]` the elements from `a` up to `b` (a bound that is a sum in parentheses, `xs[i ‥ (i + 3)]`: written `xs[i ‥ i + 3]` it is `xs[(i ‥ i) + 3]`, empty, and the compiler warns, E0215; read where it is used, not copied first: `+/ xs[a ‥ b]` is a loop over `xs` itself; one kept in a variable is made once). `xs[is] = vs` writes `vs` at the indices `is` of a `let mut` list (a scatter, beside `⊇`'s gather), and `xs[is] = v` writes `v` at all of them.
* **Matrices as lists of rows.** `∘.` makes a list of rows (`[[i64]]`), and `∙`, `⍤` and `⌹` take one, typed, or a matrix made by `⥊` (given back as one). `m ⍤ 1 ¨ f` visits a matrix's rows where `m ¨ f` visits its numbers. `a +∙× b` of matrices is `⊠`'s product (the platform's BLAS for floats); other functions fold left to right, rows on all cores. Shapes that do not fit are an error when checking where the types know the lengths, else when running.
* **Neighbours without lists of them.** `xs ↕ n ¨ f` and `xs ⌺ (k, f)` give `f` each window or neighbourhood as a list it reads, never made as a list of lists: with `k` (or `n`) written in the program and a neighbourhood of at most 16, the reads are written out and kept in registers, and a reduction of them (`nb => +/ (weights × nb)`) is the pixel's own loop. A larger one (5×5, 7×7) read once that way is summed as it is read, its steps written out, never made per pixel. `img ⌺ (k, f) ¨ (r => bytes::from(r))` writes each row's bytes as the row is made. Rows of a stencil are read once per row; all rows should have the middle row's length.
* **The first matches stop early.** `⍸ (pat ⍷ xs) ↑ k`, `⍸ (xs ¨ f) ↑ k` and `⍸ (⍳ n ¨ f) ↑ k` (`k` written in the program) search in rounds, each split among the cores, and stop after the round that finds `k`: `⍸ ("needle" ⍷ text) ↑ 1` does not read the whole text when the needle is near its start.
* **Grouped reductions.** `keys ⌸ values ▷ +/` makes no lists of values: each core keeps a table for its part of the lists, and the tables are merged in order at the end (the keys still in order of first appearance, the result the same on any number of cores). One value stands for every key (`keys ⌸ 1 ▷ +/`, the counts).
* **`≡` and `==`.** `==` on lists compares element by element and gives a list of truth values (two lists of different lengths stop the program); `≡` compares the whole values and gives one. Like every primitive, `≡` binds tighter than arithmetic: `a ≡ b + 1` is `(a ≡ b) + 1`, so write `a ≡ (b + 1)`.
* **`∊` against a set written in the program.** `x ∊ (lo ‥ hi)` is `lo <= x and x < hi`, the range in parentheses since a glyph takes the operand right after it (`‥` stops before `hi`, as everywhere: `` c ∊ (`a` ‥ `{`) `` for a lowercase letter), and `x ∊ [1 3 5]`, up to 16 numbers or characters, one comparison each (a bit test or a small table in the machine code), for a whole number `x`.

### Numbers (0.4.6)

| Glyph | Word | Digraph | Arity | Meaning |
|---|---|---|---|---|
| `⊗` | `kron` | `\6` | 2 | `a ⊗ b`: the tensor (Kronecker) product. Of two matrices (lists of rows, or made by `⥊`), each number of `a` times the whole of `b`, in blocks: an `m×n` and a `p×q` give an `mp×nq`; of two vectors, every product, `a`'s index the slower (`≢ a × ≢ b` numbers); a matrix and a vector: the vector as one row; two numbers: their product |
| `†` | `adjoint` | `\'` | 1 | `† m`: the conjugate transpose, rows become columns and each complex number its conjugate; for real numbers the same as `⍉`; a vector or a number: each conjugated |

```mimic
[1 2] ⊗ [10 20 30]                 // [10 20 30 20 40 60]
[[1 2] [3 4]] ⊗ [[0 1] [1 0]]      // [[0 1 0 2] [1 0 2 0] [0 3 0 4] [3 0 4 0]]
† [[1j1 2j¯1] [0j3 4j0]]           // [[1j¯1 0j¯3] [2j1 4j0]]
```


### Arrays of rank 2 and more

```mimic
let m = ⍳ 6 ⥊ [2 3]        // [[0 1 2]
                           //  [3 4 5]]
⍴ m                        // [2 3]
≢ m                        // 2: the leading axis (rows)
m[1]                       // [3 4 5]: a row
m[1, 2]                    // 5
m + 10, m * m, m > 2       // elementwise, same shapes (or a scalar)
m ▷ +/                     // [3 12]: reductions work along each row
⍉ m ▷ +/                   // [3 5 7]: column sums
m ⊠ ⍉ m                    // matrix product
m ↑ 1, ⌽ m                 // take / drop / reverse act on rows
concat(m, m)               // [4 3]: rows under rows
concat(m, m, axis: 1)      // [2 6]: side by side
m ¨ f                      // keeps the shape
let mut g = 0 ⥊ [3 3]
g[1, 1] = 5                // one index per dimension: an element
g[0] = [7 8 9]             // fewer: a whole row (a number fills it)
```

How matrices behave:
* **Storage.** Elements are stored flat in row-major order, so elementwise operations are the same fused, parallel loops as for vectors.
* **Shapes must match.** Operands of an elementwise operation must have the same shape, or one of them must be a scalar. Where both sizes are known when checking, a mismatch is an error (E0217); otherwise it stops the program with `shape mismatch: [2 3] vs [3 2]`.
* **Primitives bind tightly.** Like every dyadic primitive, `⥊` binds tighter than arithmetic: `(⍳ 6) * 2 ⥊ [2 3]` reshapes `2`. Use parentheses, or the pipe, which binds loosest: `(⍳ 6) * 2 ▷ reshape([2 3])`.
* **Matrix product speed.** `⊠` on floats uses the platform BLAS where one exists (Apple's Accelerate, which uses the matrix units, or OpenBLAS on Linux). Otherwise it uses Mimic's own packed, register-blocked kernel on all cores. A transposed operand (`⍉ a ⊠ b`, `a ⊠ ⍉ b`, or a `let` of `⍉ a` used once, by the product) is read in place, never copied.
* **List functions refuse matrices.** `push`, `sort`, `gather` and `trail` work on lists and stop on a matrix. Reshape it first.
* **Joining matrices.** `concat(a, b)` puts `b`'s rows under `a`'s (a list one rank less is one more row), and `concat(a, b, axis: 1)` puts them side by side; the other axes must agree, else the program stops naming both shapes. `axis: 1` joins lists of rows too, row by row.
* **Typing.** An array of rank 2 or more has a type: `[f64 × _ × _]` is a matrix of floats of any size, `[i64 × 2 × 3]` one of 2 rows of 3 integers, `[bool × _ × _ × _]` an array of three dimensions; each dimension is a whole number or `_`, not known. What `⥊` makes with its dimensions written out (`xs ⥊ [r c]`) or of known count (`0 ⥊ ⍴ m`) has one, and so do `⍉`, `⊠`, `⌹`, `linalg::`, `¨`, elementwise operations and reductions of it, and `m[i, j]` (an element) and `m[i]` (a row, a list). A function declares one like any other type (`fn trace(m: [f64 × _ × _]) -> f64`) and is compiled for it, its elements read in place. A value of another rank, of other elements or with a known dimension that differs is refused when checking (E0401), and so are a vector and a list of rows (`[[f64]]`: held differently, so `⥊` one, or declare `[[f64]]`); `⊠` of sizes that do not fit and an index written as a number outside a known dimension are E0217. Integers given to `[f64 × …]` become floats where they are bound, and a value whose type is known only when running is checked there. The other way round, a matrix given where a list (`[f64]`) is declared is refused too (E0401; a warning in 0.4.6): declare it `[f64 × _ × _]`.
* **Named dimensions.** In a function's parameters and result a dimension may be a name instead of a number or `_`: `fn mul(a: [f64 × n × k], b: [f64 × k × m]) -> [f64 × n × m] { a ⊠ b }`. The same name says the sizes agree: a call whose sizes are known when checking and differ is refused (E0217), and otherwise they are checked once as the function starts, one check per place a name appears again, a mismatch stopping the program with both sizes (`in a call of `mul`, the size `k` is 3 in `a` (dimension 1) but 4 in `b` (dimension 0)`). The name is the size, an `i64`, in the body: `fn trace(m: [f64 × n × n]) -> f64 { +/ (⍳ n ¨ (i => m[i, i])) }`. A list's length is named the same way, `fn dot(a: [f64 × n], b: [f64 × n]) -> f64`. A name in the result must be one a parameter names (E0217), and the result's sizes are the arguments': `mul` of a `[f64 × 2 × 3]` and a `[f64 × 3 × 4]` is a `[f64 × 2 × 4]`. The operations typed for arrays carry the names (`⊠` of `[n × k]` and `[k × m]` is `[n × m]`, `⍉` of `[r × c]` is `[c × r]`), and two different names where an operation needs the same size, `a ⊠ b` of two `[f64 × n × k]` or `a + b` of a `[n × k]` and a `[k × n]`, are E0217 (a number and a name are not: the name's size may be that number). Names are only for a function's parameters and result, not a `let` or a record's field.

**Parallelism is automatic.** Nothing needs to be declared:
* Primitives over large arrays run on all cores.
* `xs ¨ f` runs in parallel whenever `f` is pure, meaning it never reaches `print` or FFI.
* Pure recursive functions compile to interaction nets, so independent calls run on different cores. In `fib(n - 1) + fib(n - 2)`, both calls proceed at once.

**Division:** `÷` always produces `f64`. `div` (glyph `⫽`) is integer division, floored to match `%`, so `(a div b) × b + a % b == a` always holds:
* `7 div 2` is 3;
* `¯7 div 2` is ¯4.

**Loops** are replaced by words; the plan is in [roadmap.md](roadmap.md#loops-are-replaced-by-words).

## Keyword glyphs

Every keyword has a glyph, and every glyph a digraph (`\U` types `⇑`). Words and glyphs mix freely; `mimic fmt` writes them all as words, `mimic fmt --glyphs` writes `§ ƒ ← ↩ ⍝` (with the primitives' and operators' glyphs) and leaves the other keywords as words, and `mimic glyphs` lists them.

| Glyph | Word | Digraph | Glyph | Word | Digraph |
|---|---|---|---|---|---|
| `§` | `module` | `\S` | `⊡` | `type` | `\Y` |
| `ƒ` | `fn` | `\f` | `⊨` | `match` | `\K` |
| `⇑` | `pub` | `\U` | `⊕` | `with` | `\w` |
| `⇄` | `mut` | `\D` | `⇐` | `use` | `\I` |
| `←` | `let … =` | `\<` | `≔` | `as` | `\A` |
| `↩` | `=` (reassign) | `\=` | `⌁` | `extern` | `\E` |
| `⍰` | `if` | `\?` | `☡` | `unsafe` | `\W` |
| `⋄` | `else` | `\:` | `✓` | `trusted` | `\V` |
| `⏎` | `return` | `\L` | `⎘` | `include` | `\C` |
| `●` | `true` | `\1` | `⊢` | `test` | `\H` |
| `○` | `false` | `\0` | `∀` | `for` (loops, property tests) | `\F` |
| `⟳` | `while` | `\O` | `↯` | `break` | `\B` |
| `≝` | `const` | `\c` | `⟪ ⟫` | `<< >>` (a binary: [bit syntax](#bit-syntax-bytes-built-and-matched)) | `\(` `\)` |
| `▷` | `\|>` | `\>` | `→` | `->` | |
| `⇒` | `=>` | | `⍝` | `//` comment | |

```mimic
⊡ Shape = Circle(f64) | Rect(f64, f64)

⇑ ƒ area(s: Shape) → f64 {
    ⊨ s {
        Circle(r) ⇒ 3.14159 × r × r,
        Rect(w, h) ⇒ w × h,
    }
}

ƒ clamp(x: i64) → i64 {
    ⍰ x < 0 { ⏎ 0 }
    ⍰ x > 255 { 255 } ⋄ { x }
}
```

## Records, unions and `match`

**Naming rule:** type and variant names start with an **uppercase** letter, and variables and functions start with lowercase. That one rule is what keeps these apart:
* `Inc` (a variant) from `inc` (a variable);
* `User { … }` (a record) from `if ready { … }` (a block).

```mimic
type User = { name: str, age: i64 }

type Shape =
    | Circle(f64)
    | Rect(f64, f64)
    | Dot

let u = User { name: "ada", age: 36 }      // every field, in any order
let older = { u with age: u.age + 1 }      // a new record; `u` is unchanged
let moved = { u with home.city: "Paris" }  // reaches into nested records…
let done = { s with todos[i].done: true }  // …and into list elements
print(u.name)

fn area(s: Shape) -> f64 {
    match s {
        Circle(r)  => 3.14159 × r × r
        Rect(w, h) => w × h
        Dot        => 0.0
    }
}
```

* **Matching on a union must be exhaustive.** Every variant needs an arm, or there must be a final `_ =>`. The compiler names any missing variants.
* **Matching on numbers or strings needs a final `_ =>` arm.** Arrays are covered when the arms handle every length, as `[]`, `[x]`, `[x, ..rest]` do.
* **An arm with a guard covers nothing**, because the guard may be false.

**Patterns:**

| Pattern | Matches |
|---|---|
| `_` | anything |
| `n` (lowercase name) | anything, and binds it |
| `1`, `-2.5`, `"ada"`, `true` | that literal |
| `0 ‥ 13` | a number with `0 ≤ x < 13`, like the `‥` primitive |
| `Rect(w, _)` | a variant, with sub-patterns for its fields |
| `Point { x: 0, y }`, `Point { x, .. }` | a record, by field name; `..` ignores the fields not listed |
| `(a, 0)` | a tuple |
| `[]`, `[a b]`, `[first, ..rest]`, `[x, ..]` | an array or string of that length; `..rest` binds the remaining elements |
| `A \| B` | either alternative |
| `p as name` | `p`, and also binds the whole value to `name` |
| `"/users/{id: i64}"` | a route (see below) |

```mimic
match event {
    Click(Point { x: 0, y: 0 })            => "origin"
    Click(Point { x, .. } as p) if x > 2   => "right: {p}"     // guard
    Key("q" | "Q")                         => "quit"           // alternatives
    Scroll(n) as s if n < 0                => "{s} up"
    Circle(r) | Square(r)                  => "r = {r}"
    _                                      => "other"
}

if let Some(year) = get(born, "ada") { print(year) } else { print("unknown") }
```

**Rules for patterns:**
* **Guards.** `pat if cond =>` tries the arm only when `cond` is true, and `cond` can use the pattern's variables. When the guard is false, matching continues with the next arm.
* **Alternatives** must all bind the same names (E0505). Inside a larger pattern, alternatives cannot bind names yet.
* **`if let pat = value { … } else { … }`** is a two-arm `match`, and `else if` / `else if let` chain as usual.
* **Strings compare as whole values** with `==` and `!=`.
* **Records, variants and tuples compare structurally** with `==` and `!=`. Two values are equal when they have the same type (and variant) and equal fields, compared deeply through nested records, strings, lists and maps. `parse_int(s) == Some(42)` and `find(s, "x") == None` just work.
  * **Same type only.** Comparing values of two different types is a compile error (E0401), because the result would always be false.
  * **Lists compare elementwise.** `points == origin` gives a list of bools, the same as for numbers.
  * **What counts as equal.** Numbers compare by value, so `1 == 1.0`. Maps are equal when they have the same keys and values, in any order. Functions are equal only to themselves.
* **Under the hood:** records and variants are immutable, reference-counted values. `with` updates in place when nothing else shares the record, and copies otherwise.

## Strings

**Interpolation:** `"hi {u.name}, next year {u.age + 1}"`. Any expression can go inside `{ }`, and it is formatted the way `print` shows it. Write `\{` for a literal brace.

**Escapes:** `\n` `\t` `\r` `\0` `\\` `\"` `\{` `\}`; `\x1b` for an ASCII character by two hex digits (00 to 7f); `\u{1F600}` for any Unicode character by its code point (1 to 6 hex digits). There are no octal escapes: `\033` is an error that suggests `\x1b`. Anything else after `\` is an error (E0105).

**Raw strings** use single quotes: `'{"name": "Ada", "path": "C:\\dir"}'`. They have no interpolation and no escapes, which suits JSON, regular expressions and Windows paths. They end at the next `'` and cannot span lines.

## Tuples

```mimic
fn divmod(a: i64, b: i64) { (a div b, a % b) }

let (q, r) = divmod(17, 5)     // `_` skips an element
let pair = (3, "three")
print(pair.0)

match point {
    (0, _) => "on the y axis"
    (_, 0) => "on the x axis"
    _      => "elsewhere"
}
```

Tuple types are tracked statically: `(i64, str)` keeps its `i64` unboxed. They can be written in annotations like any other type: `fn divmod(a: i64, b: i64) -> (i64, i64)`, `[(str, i64)]`, `fn swap[A, B](p: (A, B)) -> (B, A)`.

## Errors without exceptions: `Option`, `Result` and `let … else`

The prelude, available everywhere, defines `type Option[T] = Some(T) | None` and `type Result[T, E] = Ok(T) | Err(E)` (see [Generics](#generics)).

```mimic
fn name_of(id: i64) -> str {
    let u: User = find(id) else { return "nobody" }   // unwraps Some / Ok
    u.name
}
```

* The `else` block runs on `None` / `Err`. It either leaves (`return`), or gives a value of the type inside, which is then used instead: `let port = parse_int(s) else { 8080 }`.
* `e else { … }` is an expression, so it also works inside others: `if 1 < ≢ args { parse_int(args[1]) else { 1086 } } else { 1086 }`, `xs ¨ (s => parse_int(s) else { 0 })`. It binds loosest, so write `(parse_int(s) else { 0 }) + 1` to add to the result.
* The unwrapped value keeps its static type. For example, `let n = parse_int(s) else { … }` gives an `i64`.
* Errors: `else` after a value that is not an `Option` or `Result` (E0406), a block giving another type (E0401), a block giving nothing (E0504).

## Concurrency: implicit futures

Mimic has no `async`, no `await` and no threads to manage. Effects come in three kinds:
* **Overlapping effects** may happen at the same time as each other: reading files, listing directories, reading the environment, the clocks, `sleep`, HTTP requests, and serving HTTP with a handler that is itself overlapping.
* **Ordered effects** happen in program order on the main thread: printing, standard input, random numbers, TCP sockets, `exit`.
* **Synchronizing effects** change what overlapping effects could read: writing, renaming or removing files, changing the environment, running programs.

The compiler works out which kind every function has, transitively, like purity. For C functions, which it cannot see inside, the `extern` block says so (`extern "C" concurrent { … }`, see [ffi.md](ffi.md#what-c-functions-do-effects)). The rules:

* **A `let` starts work early.** When `let x = f(…)` calls a function whose effects all overlap, it starts at once on its own thread. The program goes on, and waits only when the value is needed.
* **When the program waits.** It waits right before the first statement that uses `x`, before any synchronizing effect, at every `return`, and at the end of the block. The arguments are evaluated first, in order. Printing does not wait, so a program can print while its own server, running as a future, keeps answering.
* **`¨` runs overlapping functions in parallel**, just as it does pure ones. Results stay in order. A function that returns nothing (it is run only for its effects) makes `xs ¨ f` return nothing too.
* **Tasks talk through channels** (`chan::new[T]()`, `chan::send`, `chan::receive`). A long-running `let t = worker(rx)` is a task, and Mimic has no other kind of shared state between tasks.

```mimic
let a = fetch_page(url1)        // both start now
let b = fetch_page(url2)
let words = count(text)         // pure work runs meanwhile
print(a + b)                    // waits here for both

let pages = urls ¨ fetch_page   // all at once
```

**The program behaves as if it ran in order.** Because synchronizing effects wait for everything started before them, a write can never overtake an earlier read of the same file, and output never interleaves, because futures never print. The only things that may reorder are overlapping effects among themselves, and their results are the same in any order. On platforms without threads (WebAssembly), futures simply run where they are written.

## Durations and angles

`2s`, `500ms`, `1.5min`, `10us`, `3h` are `i64` nanoseconds, so `250ms + 1s` and `timeout div 1s` just work.

`90deg` is an angle: the `f64` in radians (`1.5707963267948966`), so `math::sin(30deg)` is `0.5`. (Sizes on the screen have no suffix: they are numbers of pixels, or `ui::em(1.5)` and `ui::percent(50)`; see [ui.md](ui.md).)

## Colors

`#ff8800` is a color: a `[u8 × 4]` of red, green, blue and alpha, here `[255 136 0 255]`. It is written in hex digits as in CSS: `#rgb`, `#rgba`, `#rrggbb` or `#rrggbbaa`, in either case, alpha `ff` when it is not written (`#f80` is `#ff8800`). Any other number of digits, or a letter after them, is an error (E0103). A `#` before anything but a hex digit means nothing yet.

```mimic
let orange = #ff8800                 // [255 136 0 255]: [u8 × 4]
let glass = #ffffff40                // alpha 64
let tint: [f32 × 4] = #ff8800        // [1.0 0.533 0.0 1.0]
print((orange.rgb, orange.a))        // ([255 136 0], 255)
```

* **Floats where floats are declared.** Wherever a color literal's value meets a declared `[f32 × 4]` or `[f64 × 4]`, it is its bytes divided by 255, made when compiling: the form shaders and graphics code use. That is any place a value takes a declared type (a `let`, an assignment to a variable declared so, a constant, a parameter, named or not, a record's field, `{ s with f: … }`, a function's result or `return`), the literal written there or giving the value of a block, `if` or `match` there. A color kept first in a variable of no declared type is its bytes (`[u8 × 4]`), and given later where floats are declared its bytes become floats unchanged (255.0). (They are the bytes as written: turning sRGB into linear light is the graphics code's own business.)
* **Made when running:** `color::hex("ff8800")` (with or without `#`; other text stops the program) and `color::rgba(255, 136, 0)` (alpha 255 when left out; a number outside 0 … 255 stops the program).
* **Swizzles** read and write a color's parts: `c.rgb`, `c.a`, `c.bgra` (see [Swizzles](#swizzles-vxyz)).
* `ui::`'s colors are `[u8 × 4]` (`ui::text("Total", color: #888)`); one whose alpha is 0 leaves the color to the theme.

## Route patterns

A string pattern can contain typed captures, which is how a server routes requests:

```mimic
fn route(path: str) -> str {
    match path {
        "/"                             => "home"
        "/users/{id: i64}"              => "user #{id}"
        "/users/{id: i64}/posts/{slug}" => "post {slug} by #{id}"
        _                               => "404"
    }
}
```

* Captures are `str` (the default), `i64` or `f64`.
* A capture is non-empty, never spans a `/`, and must parse as its type. `"/users/abc"` does not match `{id: i64}`.
* Two captures need text between them.

## Bit syntax: bytes built and matched

A binary, `⟪…⟫` (words `<<…>>`, digraphs `\(` `\)`), is a list of bytes written as its fields, bit after bit, most significant first, as network and file formats lay them out. The same form builds bytes and takes them apart:

```mimic
let h = ⟪4: 4, 5: 4, 0, total: 16, src: u32, dst: u32, body: bytes⟫   // a [u8]

match packet {
    ⟪4: 4, ihl: 4, _: 8, total: 16, rest: bytes⟫ if ihl >= 5 => "IPv4, {total} bytes"
    ⟪6: 4, _: bytes⟫                                       => "IPv6"
    _                                                     => "something else"
}

let ⟪size: u32, "IHDR", w: u32, h: u32, _: bytes⟫ = chunk else { return 0 }
```

* **Segments** are `value: kind`, or `value` alone for one byte. The kind is a width in bits (`4`, `16`: unsigned), a whole-number type of any width from 1 to 64 bits (`u4`, `i12`, `u16`, `u64`), the same with `le` for little-endian (`u16le`, `i32le`: whole bytes only; big-endian is the default), `f32`/`f64` (`f32le`, `f64le`), `bytes(n)` (n bytes) or `bytes` (the rest). A text, `"IHDR"`, is its bytes.
* **Building**: each value is any expression; it must fit its segment (`⟪300⟫` stops the program: `a u8 segment cannot hold 300`; mask to keep the low bits, `n & 0xFF`), a signed segment keeps the value's two's complement bits, and a `bytes` segment is a `[u8]` (of `n` bytes for `bytes(n)`). The result is a `[u8]`.
* **Matching**, in a `match` arm, an `if let` or a `let`: each value is a name to bind, `_` to skip, or a number or text the bytes must hold. A name is bound as the smallest sized type holding its width (`u4` → `u8`, `13` bits → `u16`, `i12` → `i16`, `f32` → `f32`), a `bytes` segment as a `[u8]`. Arithmetic on these wraps within the type (`sport * 3` of a `u16` wraps at 65,536): widen first to compute past it, `let p: i64 = sport`. Sizes may use names bound before them in the pattern, and any expression: `size: u16, data: bytes(size)`, `ihl: 4, _: bytes(4 * (ihl - 5))`. A pattern without `bytes` at its end matches exactly that many bytes.
* **A failed match** goes on to the next arm (a `match` on bytes needs a final `_`); `let … else { … }` runs its block, which must leave; a plain `let` stops the program with what it expected and found: `the bit pattern on line 7 does not match: 16 bytes given, it needs at least 20`.
* **Records** whose fields are whole numbers or floats are a segment kind: `⟪h: Ipv4, rest: bytes⟫` reads or writes the fields in the order they are declared, at their types' widths (`u4`: 4 bits). The record is declared in the same file.
* **Slices read in place**: a `bytes` segment, or `b[lo ‥ hi]` of bytes, bound to a name is never made while it is only read: measured, indexed, sliced again, matched by a bit pattern, walked by `for`, or passed to a function that only reads its `[u8]` parameter (such a function gets a version taking a view: the list, an offset and a length; it hands the view on the same way, to any depth, itself included). Read whole (a fold, a map, `hash::crc32`, a function that keeps its bytes), it is copied there, once; stored in a record or a list, returned, or written to, it is copied. A slice of bytes is bytes.
* **Whole bytes**: a binary is a whole number of bytes, and a `bytes` segment starts on a byte (E0218). A segment is at most 64 bits and, unaligned, spans at most 8 bytes.
* **Speed**: the length is checked once for all the segments at fixed places and once after each `bytes(n)`, not per field; each field is one to eight byte reads shifted and masked, which the compiler joins into word loads.
* **`<<` and `>>`**: written as words, `<<` starts a binary only where an expression or a pattern starts (after `=`, `(`, `,`, `=>`, `{`, an operator, a keyword or at the start of a line); after a value it shifts, and `(<<)` is the shift as a function. Right inside a binary written `<<…>>`, `>>` ends it, so a shift there goes in parentheses: `<<(x >> 4): 4, x: 4>>`; nested `>>>>` ends two. Inside a list written out, elements that are binaries are separated by commas: `[a, <<b: 8>>]` (`[a <<b …]` shifts). Written `⟪…⟫` none of this applies.

## Named and default arguments

```mimic
fn label(text: str, size: i64 = 16) -> str { "{text}@{size}" }

label("x")                  // size = 16
label("x", size: 24)
label(size: 9, text: "y")   // named arguments in any order
```

* Named arguments take their parameters; positional arguments fill the remaining parameters in order, wherever they are written: `column(gap: 12, [a, b])` gives the list to the first free parameter.
* Defaults must be constants: literals, operators on literals, arrays of literals, or unit variants.

## Lists of anything

Array literals can hold strings, records or other arrays: `["ada" "bob"]`, `[u, older]`. Indexing and `¨` work on them as usual, and their element types are tracked statically, so `users[0].age` is checked at compile time.

A list of rows of numbers or truth values written out (`[[1 2] [3 4]]`, `[[true false] [true true]]`) works row by row, as a matrix made by `⥊` does: arithmetic with a number or with another such list (`n + 1`, `n * n`), a comparison with one number (`m == false`), and every fold of each row (`[[1 2] [3 4]] ▷ +/` is `[3 7]`, `[[true false] [true true]] ▷ ∧/` is `[false true]`, as `all` is). `==` and `≠` between two lists of rows compare whole rows. A list of texts compared with one text compares each element with it (`["a" "b"] == "a"` is `[true false]`).

## Types (annotations)

The annotation types are:
* numbers: `i64`, `f64`, `i32`, `f32`, `c128`, `c64`, `bool`, the sized whole numbers `i8`, `i16`, `u8`, `u16`, `u32`, `u64` (see [Sized whole numbers](#sized-whole-numbers-i8--u64)), and C's `isize`, `usize` (which are `i64` in Mimic code);
* `str`;
* arrays: `[i64]`, `[f64]`, `[bool]`, `[str]`, `[Point]`, `[c128]`, and the compact `[f32]`, `[i32]`, `[c64]`, `[u8]`, `[i8]`, `[i16]`, `[u16]`, `[u32]`, `[u64]` (each element at its own width);
* sized lists: `[f64 × 3]`, `[i64 × 9]` (also `[i64 * 9]`): a list with its length in its type. A list of up to 16 numbers lives in registers; a longer one made with its length written out (`⍳ 81 ¨ f`) and kept in the function that makes it lives on that function's stack (up to 64 KB); its length is carried in its type at any size, so a list of another known length bound to one, passed for one or returned as one is refused when checking (E0401; written out, E0217), and so is a constant index outside it, on a name declared sized or bound to a call of a function declared to return one (E0217); a list of unknown length is checked where it is bound, and integers given to `[f64 × n]` become floats where it is bound, at any length;
* arrays of rank 2 or more (made by `⥊`): `[f64 × _ × _]`, `[i64 × 3 × 3]`, `[bool × _ × 4 × _]`, each dimension a whole number or `_` (not known); numbers and truth values only (see [Arrays of rank 2 and more](#arrays-of-rank-2-and-more));
* records and unions by name, and generic ones with type arguments: `Option[i64]`, `Pair[str, f64]`, `[Tree[str]]`;
* tuples: `(i64, str)`, and a name for one, `type V = (i64, i64, i64)` or `type Pair[A, B] = (A, B)`: the name stands for the tuple type in its module and the modules inside it (so it takes no `pub`; elsewhere write the tuple out, or declare a record);
* maps: `[str: i64]`, a map's key and value types, also worked out from a literal (`["ada": 1815]` is `[str: i64]`). A lookup has the value's type, `keys`/`values` give typed lists, and a key or value of another type is refused when checking (E0401); an integer value next to floats is promoted, as in a list;
* types from other modules by path: `http::Response`, `time::DateTime`;
* function types: `fn(i64) -> i64`.

### Swizzles: `v.xyz`

A list of numbers picks its elements by letters, as shaders do: `x y z w`, or `r g b a` for colors, the elements 0 to 3. One to four letters of one set make a swizzle: `v.x` is `v[0]`, `v.zyx` is `[v[2] v[1] v[0]]` (a `[T × 3]` of the list's own element type), and letters may repeat when reading (`v.xxyy`, `c.rrr`).

```mimic
let mut p: [f64 × 4] = [1 2 3 1]
let flat = p.xz                      // [1.0 3.0]
p.xy = p.yx                          // [2.0 1.0 3.0 1.0]
p.xyz += [0.5 0.5 0.5]
let c = #ff8800
print((c.bgr, p.www))                // ([0 136 255], [1.0 1.0 1.0])
```

* **Writing.** On a `let mut` list (or a list inside one, `s.pos.xz = q`), `v.xy = w` writes `w`'s elements into those places, and `v.zw += d`, `-=`, `×=`, `÷=` work too; each letter may be named once (`v.xx = …` is an error, E0401). One letter takes a number, more take a list of as many.
* **Where.** On lists of numbers (and truth values) only. A record's field always wins: `p.xy` on a record with a field `xy` reads the field, and records never swizzle. Tuples keep `t.0`. Mixing the sets (`v.xg`), and a letter past a length the compiler knows (`.z` of a `[f64 × 2]`), are errors when checking (E0217); on a list whose length is known only when running, a letter past its end stops the program as `v[i]` does.
* **Register moves.** A swizzle is the indices written as numbers: on a short list of `i64`, `f64` or truth values, which lives in registers, it is the elements themselves, renamed, with no instruction and no check (the fixture `tests/fixtures/llvm/swizzle_moves.mim` checks the optimised code), and LLVM's vectoriser makes a shuffle of it where the elements sit in one vector register.

### 32-bit numbers: `f32` and `i32`

`f32` and `i32` (and lists of them, `[f32]`, `[i32]`) take 4 bytes a number instead of 8. They are real types: `f32` arithmetic rounds every result to an f32, and `i32` arithmetic wraps around, as in C. An annotation converts: `let xs: [f32] = ⍳ 5 * 0.1` rounds each number to an f32, and a value an `i32` cannot hold stops the program.

* **Mixing.** Floats beat integers. Between two widths of the same kind, a list keeps its own type against a single value: `xs * 0.5` on an `[f32]` is an `[f32]`, and `ys + 1` on an `[i32]` is an `[i32]`. Otherwise the wider type wins: an `f32` times an `f64` is an `f64`.
* **Division.** `/` of integers gives an `f64`, as always; `div` keeps an `i32`.
* **Sums.** `+/` of an `[f32]` adds in f32, and of an `[i32]` wraps.
* **Numbers written in the program** take the 32-bit type of what they meet: `z * 0.5` on an `f32` is `f32`, `n + 1` on an `i32` is `i32` (wrapping), and `if c { 0 } else { n }` is an `i32`. (A float literal next to an `i32` is still an `f64`.)
* **Multiply-add.** As with `f64`, `a * b + c` on `f32` may be one fused multiply-add (one rounding instead of two) unless the program is built with `--strict-math`.
* **The GPU.** Long maps over `[f32]`, `[i32]`, `[i64]` and `[bool]` with a lot of work per element, including `xs ¨ f` with a pure numeric `f`, can run on the GPU (macOS, Metal), with the results of `--strict-math`. See [design.md](design.md#gpu-kernels).
* **The other widths** (`i8`, `i16`, `u8`, `u16`, `u32`, `u64`) follow the same rules: see the next section. (`isize` and `usize` are still `i64` in Mimic code; they keep their meaning for C functions.)

### Sized whole numbers: `i8` … `u64`

`i8`, `i16`, `i32`, `u8`, `u16`, `u32` and `u64` are real types, as `i32` is: a value of one is a register of its width, a list of them (`[u16]`) stores each element at its width (2 bytes for a `u16`, not 8), and a record field, a parameter or a result of one keeps it. They map to C's `int8_t` … `uint64_t`.

* **Arithmetic wraps within the type**, as C's unsigned arithmetic and Rust's `wrapping_*` do: `let a: u16 = 65535` then `a + 1` is `0`; an `i8` of 127 plus 1 is -128. `+ - × div % & | ^ << >> >>> ~` and negation all wrap; `+/` of a `[u16]` wraps too.
* **Numbers written in the program take the type** of the sized value they meet, when they fit: `a + 1` on a `u16` is a `u16`, `h * 16777619` on a `u32` a `u32`. One that does not fit keeps its own type (`a + 70000` is an `i64`).
* **Mixing widens**, never losing a value. Between two sized types, the result is the one that holds every value of the other (`u8` and `u16`: `u16`; `i8` and `i32`: `i32`), else the smallest signed type holding both (`u16` and `i16`: `i32`; `u32` and `i32`: `i64`); `u64` with a signed type is `u64`, as in C. A sized value next to an `i64` gives an `i64` (a `u64` gives a `u64`), and a list keeps its own type against a single value (`ys + n` on a `[u16]` is a `[u16]`), as with `i32`. A `u8`, a truth value or a character joins the other type. Floats beat whole numbers.
* **Unsigned means unsigned.** `div`, `%`, `<` and the other comparisons, `⌈ ⌊` and `>>` of `u64` numbers are unsigned, `/` gives the float of the unsigned value, and printing shows it: a `u64` of `0xFFFF_FFFF_FFFF_FFFF` prints `18446744073709551615`. (`>>` of any unsigned number fills with zeros; `>>>` of a signed one shifts the bits of its own width.)
* **Conversions.** A value goes where a wider type is declared (a `let`, a parameter, a field, a result) as it is: `let n: i64 = a` of a `u16`, a `[u8]` given to `[i64]`. A value of a wider type given where a narrower one is declared is converted and checked: one the type cannot hold stops the program (`a u16 cannot hold 70000`), as `bytes::from` does and as `i32` always did; mask first to keep the low bits (`let lo: u16 = n & 0xFFFF`). A number written in the program that the declared type cannot hold is an error when checking (E0401: `let x: u8 = 300`, `[1 70000]` given to a `[u16]`). An `i64` and a `u64` convert into each other by their bit pattern, as in C (neither holds all of the other's values, and hashing code moves between them), so a `u64` above 2^63 is written in hexadecimal: `0xcbf29ce484222325`; `-1` written for a `u64` is an error.
* **Bytes.** `u8` is the byte. An element of a `[u8]` (`b[i]`, what `¨` hands a function over one, `+/`) reads as an `i64` from 0 to 255, as before, so `b[i] << 24` and `+/ bytes` count past 255; a `u8` of its own (`let x: u8 = …`, a field, a parameter) wraps as the other types do. Arithmetic on a whole `[u8]` gives an `[i64]`, and that list given where `[u8]` is declared is stored as bytes again (each checked to be 0 … 255): `let lit: [u8] = pixels + 40` is computed and written as bytes in one fused loop.
* **In fused code and SIMD.** Maps and elementwise arithmetic over lists of sized numbers run in fused loops reading and writing each element at its width (LLVM vectorises them in lanes of that width), and `xs ¨ f` with `f` on sized numbers has a vector version as for `i32`. The `u64` operations that are unsigned (above) run one element at a time.
* **Any width.** `u1` … `u64` and `i1` … `i63` (`u4`, `u3`, `i12`) are types too, for header fields and flags: a value of one is stored in the next of 8, 16, 32 or 64 bits and computed on there (`u4 + u4` is a `u8`), and a value given to one (a `let`, a parameter, a field, a result) is checked against its own range: `a u3 cannot hold 8`, and a constant that cannot fit is E0401. A list of them (`[u4]`) is a list of the type they are stored as.
* **In records** a field of a sized type is held as a raw number in the record, as `i64`, `f64` and `bool` fields are, not as a box of its own.

### Complex numbers: `c128` and `c64`

A complex number is written with `j` between its real and imaginary parts, each a number as written anywhere else: `3j4` is 3 + 4i, `¯2j0.5` is −2 + 0.5i, `0j¯1` is −i (`¯` for a negative part, as in `¯3`; `-3j4` is the negation of `3j4`). `math::complex(re, im)` makes one from two floats, and `math::cis(θ)` is cos θ + i sin θ.

* **Two types.** `c128` holds two `f64` (a literal is one), `c64` two `f32`, rounded after every operation as `f32` arithmetic is; an annotation converts (`let s: c64 = 0.1j0.2`, `let zs: [c64] = …`). They are real types: a complex number is a pair of floats in registers, and a list of them stores the pairs one after another, as C's `double _Complex` arrays (16 bytes an element; 8 for `c64`).
* **Arithmetic.** `+ - × ÷`, negation, `==` and `≠`, with complex or real numbers on either side (a real number is one with an imaginary part of 0): `2.5 × 3j4` is `7.5j10`. Division does not overflow on the way (Smith's method). Complex beats every real type; `c64` against `c128` or `f64` follows the rules of `f32` against `f64`.
* **No order.** `<`, `<=`, `>`, `>=`, `⌈`, `⌊`, `div`, `%` and the bit operators on a complex number are an error when checking (E0407); compare magnitudes, `math::abs(z) < math::abs(w)`, or parts.
* **The math module.** `math::re(z)` and `math::im(z)` (the parts, `f64`), `math::conj(z)`, `math::abs(z)` (the magnitude |z|, an `f64`; `∣ z` too), `math::arg(z)` (the angle, `atan2` of the parts), `math::exp(z)` and `math::sqrt(z)` (the principal root: `math::sqrt(¯4j0)` is `0j2`). On a real number `re`, `conj` and `abs` keep their meaning and `im` is 0.
* **Printing** writes a complex number as its literal: `3j4`, `¯2j0.5`, `1.5j¯1`, each part with the fewest digits that read back as the same number (a zero part as `0`, whatever its sign).
* **Lists.** `[1j1 2j0 0j¯3]` is a `[c128]`; a list mixing real and complex numbers is complex. `+/` and `×/` add and multiply them, `¨`, `⌽`, `↑`, `↓`, indexing, `xs[i] = z`, `∘.`, `⍉`, `⊠` and `+∙×` take them, and so do `⊗` and `†`. `⌈/`, `⌊/`, `⍋` and `⍒` do not (no order).

### Generics

Types and functions can take type parameters, written in `[ ]` after the name, the same brackets as array types. Type parameters start with an uppercase letter.

```mimic
type Pair[A, B] = { first: A, second: B }
type Tree[T] = Leaf | Node(Tree[T], T, Tree[T])

fn first[T](xs: [T]) -> Option[T] {
    match xs { [x, ..] => Some(x), _ => None }
}
fn swap[A, B](p: Pair[A, B]) -> Pair[B, A] { Pair { first: p.second, second: p.first } }

first([3 1 2])            // Some(3): an Option[i64]
first(["x" "y"])          // Some("x"): an Option[str]
```

* **Explicit type arguments.** A function whose result type cannot be inferred from its arguments takes its type arguments in `[…]` right after its name: `json::decode[User](text)`. Only the standard library declares such functions so far.
* **Type arguments are inferred.** You never write `first[i64](…)`. `Some(42)` is an `Option[i64]`, and `Pair { first: 1, second: "one" }` is a `Pair[i64, str]`. `None` and `Leaf` take their type arguments from where they are used.
* **Mismatches are compile errors.** For example, `let o: Option[str] = Some(3)` is an error (E0401). So is calling `or_else(Some(1), "s")` against `fn or_else[T](o: Option[T], d: T)`, because `T` would have to be both `i64` and `str`. The wrong number of type arguments is E0411.
* **Generic code runs as fast as hand-written code.** Every function is compiled once per combination of argument types it is called with, so `first` on `[i64]` and `first` on `[str]` are separate, fully typed functions. A value taken out of an `Option[i64]`, by `match`, `let … else` or `or_else`, is a plain machine integer.
* **Values look the same whatever their type arguments.** An `Option[i64]` and an `Option[str]` share one runtime layout, so generic types add no code size.
* **A generic type named without arguments means any instance.** `fn f(o: Option)` accepts every `Option`.
* **`Option[T]` and `Result[T, E]`** in the prelude are ordinary generic unions: `type Option[T] = Some(T) | None`.
* **`<`, `<=`, `>`, `>=` on two strings** compare them as whole values, in byte-wise lexicographic order, the same way `==` does. A sorted tree of strings therefore works with the same code as a tree of numbers.

In M1, annotations on parameters, return values and `let` are checked at runtime. A violation is a `type error` panic.

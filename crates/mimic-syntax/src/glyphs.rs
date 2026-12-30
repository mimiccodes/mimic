//! The glyph table: single source of truth for glyph ↔ word ↔ ASCII digraph.
//!
//! Every primitive and every glyph-able piece of syntax appears here exactly
//! once. The lexer, `mimic glyphs`, the docs and the runtime opcode numbering
//! are all derived from this table.

/// Array primitives. The discriminant is the runtime opcode (see runtime/mimic_rt.h).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Prim {
    Iota = 0,
    Shape = 1,
    Reverse = 2,
    Sum = 3,
    Product = 4,
    Maximum = 5,
    Minimum = 6,
    Len = 7,
    Print = 8,
    Take = 9,
    Drop = 10,
    Keep = 11,
    Each = 12,
    Range = 13,
    /// Lowered by the parser to binary/unary operators (never reach the runtime as prims).
    Max = 14,
    Min = 15,
    Abs = 16,
    /// Loop words: higher-order, with function operands (never runtime prims).
    Gather = 17,
    Trail = 18,
    Evolve = 19,
    Settle = 20,
    /// Arrays of rank ≥ 2.
    Reshape = 21,
    Transpose = 22,
    MatMul = 23,
    /// The array core (0.4.5). These never reach the runtime as opcodes:
    /// the checker writes the ones implemented as calls of the standard
    /// library (`mimic_check::glyphs`) and refuses the rest (E0203).
    GradeUp = 24,
    GradeDown = 25,
    Where = 26,
    In = 27,
    Find = 28,
    IndexOf = 29,
    Select = 30,
    Group = 31,
    Rank = 32,
    /// `xs ∘.f ys`: its arguments are `xs`, `f`, `ys`.
    Outer = 33,
    /// `a f∙g b`: its arguments are `a`, `f`, `g`, `b`.
    Inner = 34,
    Windows = 35,
    Stencil = 36,
    ShiftRight = 37,
    ShiftLeft = 38,
    Rotate = 39,
    Encode = 40,
    Decode = 41,
    /// `b ⌹ m` (solve), and `⌹ m` (the inverse): the one glyph used both ways.
    Solve = 42,
    Sqrt = 43,
    /// `a ≡ b`: whole-value equality, one truth value.
    DeepEqual = 44,
    /// Numbers (0.4.6). `a ⊗ b`: the tensor (Kronecker) product.
    Kron = 45,
    /// `† m`: the conjugate transpose.
    Adjoint = 46,
}

pub struct PrimInfo {
    pub prim: Prim,
    pub glyph: &'static str,
    pub word: &'static str,
    /// Backslash digraph for typing the glyph on an ASCII keyboard (`\i` → `⍳`).
    pub digraph: Option<&'static str>,
    /// ASCII spelling that the lexer also accepts (e.g. `*/` for `×/`).
    pub ascii: Option<&'static str>,
    pub arity: usize,
    pub doc: &'static str,
}

pub const PRIMS: &[PrimInfo] = &[
    PrimInfo { prim: Prim::Iota, glyph: "⍳", word: "iota", digraph: Some("\\i"), ascii: None, arity: 1, doc: "⍳ n → [0 1 … n-1]" },
    PrimInfo { prim: Prim::Shape, glyph: "⍴", word: "shape", digraph: Some("\\r"), ascii: None, arity: 1, doc: "shape of an array ([] for scalars)" },
    PrimInfo { prim: Prim::Reverse, glyph: "⌽", word: "reverse", digraph: Some("\\o"), ascii: None, arity: 1, doc: "reverse a vector" },
    PrimInfo { prim: Prim::Sum, glyph: "+/", word: "sum", digraph: None, ascii: None, arity: 1, doc: "sum reduction" },
    PrimInfo { prim: Prim::Product, glyph: "×/", word: "product", digraph: None, ascii: Some("*/"), arity: 1, doc: "product reduction" },
    PrimInfo { prim: Prim::Maximum, glyph: "⌈/", word: "maximum", digraph: Some("\\M"), ascii: None, arity: 1, doc: "maximum reduction" },
    PrimInfo { prim: Prim::Minimum, glyph: "⌊/", word: "minimum", digraph: Some("\\m"), ascii: None, arity: 1, doc: "minimum reduction" },
    PrimInfo { prim: Prim::Len, glyph: "≢", word: "len", digraph: Some("\\#"), ascii: None, arity: 1, doc: "length (tally) of the leading axis" },
    PrimInfo { prim: Prim::Print, glyph: "⎕", word: "print", digraph: Some("\\p"), ascii: None, arity: 1, doc: "print a value followed by a newline" },
    PrimInfo { prim: Prim::Take, glyph: "↑", word: "take", digraph: Some("\\^"), ascii: None, arity: 2, doc: "xs ↑ n → first n (last n if n<0)" },
    PrimInfo { prim: Prim::Drop, glyph: "↓", word: "drop", digraph: Some("\\v"), ascii: None, arity: 2, doc: "xs ↓ n → drop first n (last n if n<0)" },
    PrimInfo { prim: Prim::Keep, glyph: "⌿", word: "keep", digraph: Some("\\k"), ascii: None, arity: 2, doc: "xs ⌿ counts → replicate/filter by mask" },
    PrimInfo { prim: Prim::Each, glyph: "¨", word: "each", digraph: Some("\\e"), ascii: None, arity: 2, doc: "xs ¨ f → apply f to every element" },
    PrimInfo { prim: Prim::Range, glyph: "‥", word: "range", digraph: Some("\\."), ascii: None, arity: 2, doc: "lo ‥ hi → [lo lo+1 … hi-1]" },
    PrimInfo { prim: Prim::Max, glyph: "⌈", word: "max", digraph: Some("\\u"), ascii: None, arity: 2, doc: "a ⌈ b → larger of a and b (elementwise)" },
    PrimInfo { prim: Prim::Min, glyph: "⌊", word: "min", digraph: Some("\\d"), ascii: None, arity: 2, doc: "a ⌊ b → smaller of a and b (elementwise)" },
    PrimInfo { prim: Prim::Abs, glyph: "∣", word: "abs", digraph: Some("\\a"), ascii: None, arity: 1, doc: "∣ x → absolute value (elementwise)" },
    PrimInfo { prim: Prim::Gather, glyph: "∕", word: "gather", digraph: Some("\\g"), ascii: None, arity: 2, doc: "xs ▷ gather(f) → combine everything with f (parallel tree; f associative)" },
    PrimInfo { prim: Prim::Trail, glyph: "⍀", word: "trail", digraph: Some("\\t"), ascii: None, arity: 2, doc: "xs ▷ trail(f) → running results of f (parallel prefix; f associative)" },
    PrimInfo { prim: Prim::Evolve, glyph: "⍣", word: "evolve", digraph: Some("\\P"), ascii: None, arity: 3, doc: "x ▷ evolve(n, f) → apply f to the state n times" },
    PrimInfo { prim: Prim::Settle, glyph: "⍥", word: "settle", digraph: Some("\\s"), ascii: None, arity: 3, doc: "x ▷ settle(f, done) → apply f until done(x) holds" },
    PrimInfo { prim: Prim::Reshape, glyph: "⥊", word: "reshape", digraph: Some("\\R"), ascii: None, arity: 2, doc: "xs ⥊ [2 3] → the elements of xs as a 2×3 matrix (repeated to fill)" },
    PrimInfo { prim: Prim::Transpose, glyph: "⍉", word: "transpose", digraph: Some("\\T"), ascii: None, arity: 1, doc: "⍉ m → rows become columns (reverses the axes)" },
    PrimInfo { prim: Prim::MatMul, glyph: "⊠", word: "matmul", digraph: Some("\\X"), ascii: None, arity: 2, doc: "a ⊠ b → matrix product (vectors act as a row or a column)" },
    // the array core (0.4.5)
    PrimInfo { prim: Prim::GradeUp, glyph: "⍋", word: "grade_up", digraph: Some("\\+"), ascii: None, arity: 1, doc: "⍋ xs → the indices that sort xs ascending, equal elements in order (xs ⊇ ⍋ xs is sorted)" },
    PrimInfo { prim: Prim::GradeDown, glyph: "⍒", word: "grade_down", digraph: Some("\\-"), ascii: None, arity: 1, doc: "⍒ xs → the indices that sort xs descending, equal elements in order" },
    PrimInfo { prim: Prim::Where, glyph: "⍸", word: "where", digraph: Some("\\@"), ascii: None, arity: 1, doc: "⍸ mask → the indices where mask is true (⍸ [○ ● ●] is [1 2]; counts repeat an index)" },
    PrimInfo { prim: Prim::In, glyph: "∊", word: "in", digraph: Some("\\n"), ascii: None, arity: 2, doc: "x ∊ ys → whether x occurs in ys (for each element when x is a list)" },
    PrimInfo { prim: Prim::Find, glyph: "⍷", word: "occurs", digraph: Some("\\h"), ascii: None, arity: 2, doc: "pat ⍷ xs → a mask of where pat starts as a run in xs ([1 2] ⍷ [1 2 1 2] is [● ○ ● ○]); ⍸ (pat ⍷ xs) ↑ 1, the first, stops searching once found" },
    PrimInfo { prim: Prim::IndexOf, glyph: "⊐", word: "index_of", digraph: Some("\\l"), ascii: None, arity: 2, doc: "xs ⊐ ys → each y's first position in xs, or ≢ xs where it is not there" },
    PrimInfo { prim: Prim::Select, glyph: "⊇", word: "select_at", digraph: Some("\\j"), ascii: None, arity: 2, doc: "xs ⊇ is → the elements of xs at the indices is (xs[is] too; xs[is] = vs writes them)" },
    PrimInfo { prim: Prim::Group, glyph: "⌸", word: "group", digraph: Some("\\G"), ascii: None, arity: 2, doc: "keys ⌸ values → a map from each key to its values, keys in order of first appearance; keys ⌸ values ▷ +/ (⌈/ ⌊/ ×/) reduces each key's, keys ⌸ 1 ▷ +/ counts" },
    PrimInfo { prim: Prim::Rank, glyph: "⍤", word: "at_rank", digraph: Some("\\J"), ascii: None, arity: 2, doc: "m ⍤ k → m's cells of rank k, a list: a matrix's rows for 1 (m ⍤ 1 ¨ f is f of each row), its numbers for 0" },
    PrimInfo { prim: Prim::Outer, glyph: "∘.", word: "outer_product", digraph: Some("\\*"), ascii: None, arity: 3, doc: "xs ∘.f ys → f of every pair, a list of rows, one for each of xs ([1 2] ∘.× [3 4] is [[3 4] [6 8]])" },
    PrimInfo { prim: Prim::Inner, glyph: "∙", word: "inner_product", digraph: Some("\\N"), ascii: None, arity: 4, doc: "a f∙g b → f folding g of pairs: +∙× is the dot product of two vectors and the matrix product of two matrices" },
    PrimInfo { prim: Prim::Windows, glyph: "↕", word: "sliding", digraph: Some("\\8"), ascii: None, arity: 2, doc: "xs ↕ n → every run of n neighbours, ≢ xs - n + 1 lists ([1 2 3] ↕ 2 is [[1 2] [2 3]]); xs ↕ n ¨ f never makes them" },
    PrimInfo { prim: Prim::Stencil, glyph: "⌺", word: "stencil", digraph: Some("\\Z"), ascii: None, arity: 2, doc: "xs ⌺ (3, f) → f of each element's 3 neighbours (of a list of rows: its 3×3, row by row), reads past an edge taking the edge's element; xs ⌺ (3, f, fill) reads fill there" },
    PrimInfo { prim: Prim::ShiftRight, glyph: "»", word: "shift_right", digraph: Some("\\]"), ascii: None, arity: 2, doc: "xs » n → xs moved n places right, 0 (○, \"\") filling the start; xs » (n, fill)" },
    PrimInfo { prim: Prim::ShiftLeft, glyph: "«", word: "shift_left", digraph: Some("\\["), ascii: None, arity: 2, doc: "xs « n → xs moved n places left, 0 (○, \"\") filling the end; xs « (n, fill)" },
    PrimInfo { prim: Prim::Rotate, glyph: "⊖", word: "rotate", digraph: Some("\\Q"), ascii: None, arity: 2, doc: "xs ⊖ n → xs rotated n places left (right when n < 0): [1 2 3] ⊖ 1 is [2 3 1]" },
    PrimInfo { prim: Prim::Encode, glyph: "⊤", word: "encode_base", digraph: Some("\\2"), ascii: None, arity: 2, doc: "radices ⊤ n → n as digits in those radices ([24 60 60] ⊤ 3661 is [1 1 1]; 0 keeps the rest)" },
    PrimInfo { prim: Prim::Decode, glyph: "⊥", word: "decode_base", digraph: Some("\\b"), ascii: None, arity: 2, doc: "base ⊥ digits → the number they make (2 ⊥ [1 0 1] is 5; [24 60 60] ⊥ [1 1 1] is 3661)" },
    PrimInfo { prim: Prim::Solve, glyph: "⌹", word: "matdiv", digraph: Some("\\4"), ascii: None, arity: 2, doc: "b ⌹ m → x where m ⊠ x is b (f64, partial pivoting; singular: an error); ⌹ m → the inverse" },
    PrimInfo { prim: Prim::Sqrt, glyph: "√", word: "sqrt", digraph: Some("\\q"), ascii: None, arity: 1, doc: "√ x → the square root, an f64 (elementwise on lists)" },
    PrimInfo { prim: Prim::DeepEqual, glyph: "≡", word: "deep_equal", digraph: Some("\\3"), ascii: None, arity: 2, doc: "a ≡ b → whether a and b are the same whole value, one truth value: numbers, texts, lists (of lists too), records, tuples, maps and variants compared all the way down ([1 2] ≡ [1 2] is ●; [1 2] ≡ [1 2 3] is ○); NaN is ≡ to nothing" },
    // numbers (0.4.6)
    PrimInfo { prim: Prim::Kron, glyph: "⊗", word: "kron", digraph: Some("\\6"), ascii: None, arity: 2, doc: "a ⊗ b → the tensor (Kronecker) product: of two matrices, each element of a times the whole of b, in blocks ([[1 2] [3 4]] ⊗ [[0 1] [1 0]] is 4×4); of two vectors, every product, ≢ a × ≢ b long; a number multiplies" },
    PrimInfo { prim: Prim::Adjoint, glyph: "†", word: "adjoint", digraph: Some("\\'"), ascii: None, arity: 1, doc: "† m → the conjugate transpose: rows become columns and each complex number its conjugate (for real numbers the same as ⍉)" },
];

impl Prim {
    pub fn info(self) -> &'static PrimInfo {
        // PRIMS is in the order of the discriminants (a test checks)
        &PRIMS[self as usize]
    }
    pub fn arity(self) -> usize {
        self.info().arity
    }
    /// The primitive a word names. A match on the bytes, not a search of
    /// [`PRIMS`]: the lexer asks it of every name it reads (a test checks
    /// it agrees with the table).
    pub fn from_word(w: &str) -> Option<Prim> {
        Some(match w {
            "iota" => Prim::Iota,
            "shape" => Prim::Shape,
            "reverse" => Prim::Reverse,
            "sum" => Prim::Sum,
            "product" => Prim::Product,
            "maximum" => Prim::Maximum,
            "minimum" => Prim::Minimum,
            "len" => Prim::Len,
            "print" => Prim::Print,
            "take" => Prim::Take,
            "drop" => Prim::Drop,
            "keep" => Prim::Keep,
            "each" => Prim::Each,
            "range" => Prim::Range,
            "max" => Prim::Max,
            "min" => Prim::Min,
            "abs" => Prim::Abs,
            "gather" => Prim::Gather,
            "trail" => Prim::Trail,
            "evolve" => Prim::Evolve,
            "settle" => Prim::Settle,
            "reshape" => Prim::Reshape,
            "transpose" => Prim::Transpose,
            "matmul" => Prim::MatMul,
            "grade_up" => Prim::GradeUp,
            "grade_down" => Prim::GradeDown,
            "where" => Prim::Where,
            "in" => Prim::In,
            "occurs" => Prim::Find,
            "index_of" => Prim::IndexOf,
            "select_at" => Prim::Select,
            "group" => Prim::Group,
            "at_rank" => Prim::Rank,
            "outer_product" => Prim::Outer,
            "inner_product" => Prim::Inner,
            "sliding" => Prim::Windows,
            "stencil" => Prim::Stencil,
            "shift_right" => Prim::ShiftRight,
            "shift_left" => Prim::ShiftLeft,
            "rotate" => Prim::Rotate,
            "encode_base" => Prim::Encode,
            "decode_base" => Prim::Decode,
            "matdiv" => Prim::Solve,
            "sqrt" => Prim::Sqrt,
            "deep_equal" => Prim::DeepEqual,
            "kron" => Prim::Kron,
            "adjoint" => Prim::Adjoint,
            _ => return None,
        })
    }
    /// The primitive a glyph of one character stands for.
    pub fn from_glyph(c: char) -> Option<Prim> {
        Some(match c {
            '⍳' => Prim::Iota,
            '⍴' => Prim::Shape,
            '⌽' => Prim::Reverse,
            '≢' => Prim::Len,
            '⎕' => Prim::Print,
            '↑' => Prim::Take,
            '↓' => Prim::Drop,
            '⌿' => Prim::Keep,
            '¨' => Prim::Each,
            '‥' => Prim::Range,
            '⌈' => Prim::Max,
            '⌊' => Prim::Min,
            '∣' => Prim::Abs,
            '∕' => Prim::Gather,
            '⍀' => Prim::Trail,
            '⍣' => Prim::Evolve,
            '⍥' => Prim::Settle,
            '⥊' => Prim::Reshape,
            '⍉' => Prim::Transpose,
            '⊠' => Prim::MatMul,
            '⍋' => Prim::GradeUp,
            '⍒' => Prim::GradeDown,
            '⍸' => Prim::Where,
            '∊' => Prim::In,
            '⍷' => Prim::Find,
            '⊐' => Prim::IndexOf,
            '⊇' => Prim::Select,
            '⌸' => Prim::Group,
            '⍤' => Prim::Rank,
            '∙' => Prim::Inner,
            '↕' => Prim::Windows,
            '⌺' => Prim::Stencil,
            '»' => Prim::ShiftRight,
            '«' => Prim::ShiftLeft,
            '⊖' => Prim::Rotate,
            '⊤' => Prim::Encode,
            '⊥' => Prim::Decode,
            '⌹' => Prim::Solve,
            '√' => Prim::Sqrt,
            '≡' => Prim::DeepEqual,
            '⊗' => Prim::Kron,
            '†' => Prim::Adjoint,
            _ => return None,
        })
    }
}

/// Glyph spellings of syntax (keywords and operators).
pub struct SyntaxGlyph {
    pub glyph: &'static str,
    pub word: &'static str,
    pub digraph: Option<&'static str>,
    pub doc: &'static str,
}

pub const SYNTAX_GLYPHS: &[SyntaxGlyph] = &[
    SyntaxGlyph { glyph: "§", word: "module", digraph: Some("\\S"), doc: "module declaration" },
    SyntaxGlyph { glyph: "ƒ", word: "fn", digraph: Some("\\f"), doc: "function declaration" },
    SyntaxGlyph { glyph: "←", word: "let … =", digraph: Some("\\<"), doc: "x ← 5  ≡  let x = 5" },
    SyntaxGlyph { glyph: "↩", word: "=", digraph: Some("\\="), doc: "x ↩ x + 1  (reassign a mut binding)" },
    SyntaxGlyph { glyph: "+↩", word: "+=", digraph: Some("+\\="), doc: "x +↩ 1  (x ↩ x + 1; also -↩ ×↩ ÷↩, -= *= /=)" },
    SyntaxGlyph { glyph: "▷", word: "|>", digraph: Some("\\>"), doc: "left-to-right pipeline" },
    SyntaxGlyph { glyph: "→", word: "->", digraph: None, doc: "return type" },
    SyntaxGlyph { glyph: "⇒", word: "=>", digraph: None, doc: "lambda arrow" },
    SyntaxGlyph { glyph: "×", word: "*", digraph: Some("\\x"), doc: "multiply" },
    SyntaxGlyph { glyph: "÷", word: "/", digraph: Some("\\/"), doc: "divide (always f64)" },
    SyntaxGlyph { glyph: "⫽", word: "div", digraph: Some("\\%"), doc: "integer division, floored (7 div 2 = 3, ¯7 div 2 = ¯4)" },
    SyntaxGlyph { glyph: "≠", word: "!=", digraph: None, doc: "not equal" },
    SyntaxGlyph { glyph: "≤", word: "<=", digraph: None, doc: "less or equal" },
    SyntaxGlyph { glyph: "≥", word: ">=", digraph: None, doc: "greater or equal" },
    SyntaxGlyph { glyph: "∧", word: "and", digraph: Some("\\&"), doc: "logical and (elementwise)" },
    SyntaxGlyph { glyph: "∨", word: "or", digraph: Some("\\|"), doc: "logical or (elementwise)" },
    SyntaxGlyph { glyph: "¬", word: "not", digraph: Some("\\!"), doc: "logical not (elementwise)" },
    SyntaxGlyph { glyph: "¯", word: "-", digraph: Some("\\_"), doc: "high minus for negative literals: ¯3" },
    SyntaxGlyph { glyph: "⍝", word: "//", digraph: None, doc: "line comment" },
    SyntaxGlyph { glyph: "⋔", word: "arms", digraph: Some("\\y"), doc: "arms (a = …) { … arm(x) … arm(y) }: parallel divide and conquer" },
    SyntaxGlyph { glyph: "⍬", word: "[] of i64", digraph: Some("\\z"), doc: "an empty list of i64; ⍬[f64], ⍬[str], ⍬[Point]: of that element type" },
    SyntaxGlyph { glyph: "⇑", word: "pub", digraph: Some("\\U"), doc: "public: visible outside its module (⇑ ƒ area(…))" },
    SyntaxGlyph { glyph: "⇄", word: "mut", digraph: Some("\\D"), doc: "mutable binding (⇄ x ← 0)" },
    SyntaxGlyph { glyph: "⍰", word: "if", digraph: Some("\\?"), doc: "if (⍰ x > 0 { … } ⋄ { … })" },
    SyntaxGlyph { glyph: "⋄", word: "else", digraph: Some("\\:"), doc: "else, and `e ⋄ { … }`: the value inside an Option or Result, else the block" },
    SyntaxGlyph { glyph: "⏎", word: "return", digraph: Some("\\L"), doc: "return from the function" },
    SyntaxGlyph { glyph: "⇐", word: "use", digraph: Some("\\I"), doc: "use a module (⇐ text)" },
    SyntaxGlyph { glyph: "≔", word: "as", digraph: Some("\\A"), doc: "rename in `use` (⇐ text ≔ t)" },
    SyntaxGlyph { glyph: "⌁", word: "extern", digraph: Some("\\E"), doc: "functions from C (⌁ \"C\" { … })" },
    SyntaxGlyph { glyph: "☡", word: "unsafe", digraph: Some("\\W"), doc: "unsafe block: calls into C" },
    SyntaxGlyph { glyph: "✓", word: "trusted", digraph: Some("\\V"), doc: "trusted extern: C calls outside `unsafe`" },
    SyntaxGlyph { glyph: "⊡", word: "type", digraph: Some("\\Y"), doc: "type declaration (⊡ Point = { x: f64, y: f64 })" },
    SyntaxGlyph { glyph: "⊨", word: "match", digraph: Some("\\K"), doc: "match on patterns" },
    SyntaxGlyph { glyph: "⊕", word: "with", digraph: Some("\\w"), doc: "{ r ⊕ f: x }: a record with fields replaced" },
    SyntaxGlyph { glyph: "●", word: "true", digraph: Some("\\1"), doc: "true" },
    SyntaxGlyph { glyph: "○", word: "false", digraph: Some("\\0"), doc: "false" },
    SyntaxGlyph { glyph: "⊢", word: "test", digraph: Some("\\H"), doc: "a test block (⊢ \"adds\" { expect(1 + 1 == 2) })" },
    SyntaxGlyph { glyph: "∀", word: "for", digraph: Some("\\F"), doc: "a loop over a range or a list (∀ i in 0 ‥ n { … }); a property test's inputs (⊢ \"…\" ∀ x: i64 { … })" },
    SyntaxGlyph { glyph: "≝", word: "const", digraph: Some("\\c"), doc: "≝ width: f64 = 80.0  (a module-level constant)" },
    SyntaxGlyph { glyph: "⟳", word: "while", digraph: Some("\\O"), doc: "a loop while a condition holds (⟳ i < n { … })" },
    SyntaxGlyph { glyph: "↯", word: "break", digraph: Some("\\B"), doc: "leave the innermost loop" },
    SyntaxGlyph { glyph: "⟪", word: "<<", digraph: Some("\\("), doc: "a binary's start: ⟪version: 4, length: u16, rest: bytes⟫ builds or matches bytes (`<<…>>`)" },
    SyntaxGlyph { glyph: "⟫", word: ">>", digraph: Some("\\)"), doc: "a binary's end (`>>` closes one written `<<`)" },
    SyntaxGlyph { glyph: "⎘", word: "include", digraph: Some("\\C"), doc: "a C header in an extern block (⎘ \"math.h\")" },
];

/// Expand a backslash digraph (`\i`) to its glyph.
pub fn digraph(d: &str) -> Option<&'static str> {
    PRIMS
        .iter()
        .find(|p| p.digraph == Some(d))
        .map(|p| p.glyph)
        .or_else(|| SYNTAX_GLYPHS.iter().find(|g| g.digraph == Some(d)).map(|g| g.glyph))
}

/// Human-readable table for `mimic glyphs`.
pub fn table() -> String {
    let mut s = String::from("Primitives\n  glyph  word      digraph  arity  meaning\n");
    for p in PRIMS {
        s += &format!(
            "  {:<6} {:<9} {:<8} {:<6} {}\n",
            p.glyph,
            p.word,
            p.digraph.unwrap_or(p.ascii.unwrap_or("")),
            p.arity,
            p.doc
        );
    }
    s += "\nSyntax\n  glyph  word      digraph  meaning\n";
    for g in SYNTAX_GLYPHS {
        s += &format!("  {:<6} {:<9} {:<8} {}\n", g.glyph, g.word, g.digraph.unwrap_or(""), g.doc);
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lookups_agree_with_the_table() {
        for (i, p) in PRIMS.iter().enumerate() {
            assert_eq!(p.prim as usize, i, "PRIMS in the order of the discriminants");
            assert!(p.prim.info().prim == p.prim && p.prim.info().word == p.word);
            assert_eq!(Prim::from_word(p.word), PRIMS.iter().find(|q| q.word == p.word).map(|q| q.prim), "{}", p.word);
            let mut cs = p.glyph.chars();
            if let (Some(c), None) = (cs.next(), cs.next()) {
                assert_eq!(Prim::from_glyph(c), Some(p.prim), "{}", p.glyph);
            }
        }
        // nothing else is a primitive
        for w in ["", "x", "iota2", "Iota", "sums", "le", "test"] {
            assert_eq!(Prim::from_word(w), None, "{w}");
        }
        for c in ['a', '+', '/', '×', '←', '⍝'] {
            assert_eq!(Prim::from_glyph(c), PRIMS.iter().find(|p| p.glyph == c.to_string()).map(|p| p.prim), "{c}");
        }
    }
}

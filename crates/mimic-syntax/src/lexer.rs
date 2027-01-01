//! Lexer. Glyphs and words lex to the same tokens, so the parser never sees
//! the difference between `⍳ 10 ▷ +/` and `iota 10 |> sum`.

use std::borrow::Cow;

use crate::glyphs::{self, Prim};
use crate::codes as C;
use crate::{Diag, Span};

/// A piece of an interpolated string literal: text, or the source of an `{expression}`.
#[derive(Clone, Debug, PartialEq)]
pub enum StrPart {
    Text(String),
    Code(String),
}

/// A token. Names and plain strings point into the source (nothing is
/// copied while lexing); a string with escapes holds its own text.
#[derive(Clone, Debug, PartialEq)]
pub enum Tok<'a> {
    /// a string literal containing `{…}` expressions
    Interp(Vec<StrPart>),
    Ident(&'a str),
    Int(i64),
    Float(f64),
    /// a complex number, `3j4` (real part 3, imaginary part 4)
    Complex(f64, f64),
    /// a color, `#ff8800` (`#rgb`, `#rgba`, `#rrggbb`, `#rrggbbaa`): its red,
    /// green, blue and alpha bytes, alpha `ff` when not written
    Color([u8; 4]),
    Str(Cow<'a, str>),
    Prim(Prim),
    // keywords
    Module,
    Fn,
    Let,
    Mut,
    Pub,
    If,
    Else,
    Return,
    Use,
    As,
    Extern,
    Unsafe,
    Trusted,
    True,
    False,
    Type,
    Match,
    /// `arms` / `⋔`: parallel divide-and-conquer recursion
    Arms,
    With,
    Dot,
    Bar,
    // punctuation
    LParen,
    RParen,
    LBrace,
    RBrace,
    LBracket,
    RBracket,
    Comma,
    Colon,
    PathSep,
    Arrow,
    FatArrow,
    Assign,   // =
    Reassign, // ↩
    /// `+=` `-=` `×=` `÷=` (`*=` and `/=` are the ASCII spellings, `+↩`
    /// `-↩` `×↩` `÷↩` the glyph ones)
    AddAssign,
    SubAssign,
    MulAssign,
    DivAssign,
    Bind,     // ←
    Semi,
    Newline,
    Pipe,
    // operators
    Plus,
    Minus,
    Star,
    Slash,
    Percent,
    IntDiv,
    EqEq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    And,
    Or,
    Not,
    Amp,
    Caret,
    Tilde,
    Shl,
    Shr,
    UShr,
    /// `⟪` (word `<<`, digraph `\(`): a binary of bit segments starts
    BitsOpen,
    /// `⟫` (word `>>`, digraph `\)`): it ends
    BitsClose,
    Eof,
}

impl Tok<'_> {
    pub fn describe(&self) -> String {
        match self {
            Tok::Ident(s) => format!("identifier `{s}`"),
            Tok::Int(i) => format!("integer `{i}`"),
            Tok::Float(f) => format!("number `{f}`"),
            Tok::Complex(r, i) => format!("complex number `{r}j{i}`"),
            Tok::Color([r, g, b, a]) => format!("color `#{r:02x}{g:02x}{b:02x}{a:02x}`"),
            Tok::Str(_) => "string".into(),
            Tok::Prim(p) => format!("primitive `{}` ({})", p.info().glyph, p.info().word),
            Tok::Newline => "end of line".into(),
            Tok::Eof => "end of file".into(),
            other => format!("`{}`", tok_text(other)),
        }
    }
}

fn tok_text(t: &Tok) -> &'static str {
    match t {
        Tok::Module => "module",
        Tok::Fn => "fn",
        Tok::Let => "let",
        Tok::Mut => "mut",
        Tok::Pub => "pub",
        Tok::If => "if",
        Tok::Else => "else",
        Tok::Return => "return",
        Tok::Use => "use",
        Tok::As => "as",
        Tok::Extern => "extern",
        Tok::Unsafe => "unsafe",
        Tok::Trusted => "trusted",
        Tok::Type => "type",
        Tok::Match => "match",
        Tok::Arms => "arms",
        Tok::With => "with",
        Tok::Dot => ".",
        Tok::Bar => "|",
        Tok::True => "true",
        Tok::False => "false",
        Tok::LParen => "(",
        Tok::RParen => ")",
        Tok::LBrace => "{",
        Tok::RBrace => "}",
        Tok::LBracket => "[",
        Tok::RBracket => "]",
        Tok::Comma => ",",
        Tok::Colon => ":",
        Tok::PathSep => "::",
        Tok::Arrow => "->",
        Tok::FatArrow => "=>",
        Tok::Assign => "=",
        Tok::Reassign => "↩",
        Tok::AddAssign => "+=",
        Tok::SubAssign => "-=",
        Tok::MulAssign => "×=",
        Tok::DivAssign => "÷=",
        Tok::Bind => "←",
        Tok::Semi => ";",
        Tok::Pipe => "▷",
        Tok::Plus => "+",
        Tok::Minus => "-",
        Tok::Star => "×",
        Tok::Slash => "÷",
        Tok::Percent => "%",
        Tok::IntDiv => "div",
        Tok::EqEq => "==",
        Tok::Ne => "≠",
        Tok::Lt => "<",
        Tok::Le => "≤",
        Tok::Gt => ">",
        Tok::Ge => "≥",
        Tok::And => "and",
        Tok::Or => "or",
        Tok::Not => "not",
        Tok::Amp => "&",
        Tok::Caret => "^",
        Tok::Tilde => "~",
        Tok::Shl => "<<",
        Tok::Shr => ">>",
        Tok::UShr => ">>>",
        Tok::BitsOpen => "⟪",
        Tok::BitsClose => "⟫",
        _ => "?",
    }
}

#[derive(Clone, Debug)]
pub struct Token<'a> {
    pub tok: Tok<'a>,
    pub span: Span,
    /// Raw source text of the token (used by the config parser for keys).
    pub text: &'a str,
    /// Whether whitespace precedes this token. `f(x)` is a call, `f (x)` is not.
    pub space_before: bool,
}

pub fn lex(src: &str) -> Result<Vec<Token<'_>>, Diag> {
    if src.len() >= PAR_LEX && crate::par::threads() > 1 && crate::par::parallel_infer() && !crate::par::on_worker()
        && let Some(toks) = lex_in_parts(src)
    {
        return Ok(toks);
    }
    lex_part(src, 0, src.len(), 1, true)
}

/// A source this long or longer is lexed in parts on all threads (with
/// `MIMIC_PAR_INFER`; see [`lex_in_parts`]).
const PAR_LEX: usize = 256 << 10;

/// The tokens of `src[start..end]`, `start` the start of line `line`, with
/// the `Eof` token after them when `eof`.
fn lex_part(src: &str, start: usize, end: usize, line: u32, eof: bool) -> Result<Vec<Token<'_>>, Diag> {
    // (about one token for every five bytes of source)
    let lx = Lexer { src, end, pos: start, line, col: 1, out: Vec::with_capacity((end - start) / 5 + 1), delims: Vec::new(), braces: Vec::new(), bits: Vec::new() };
    lx.run(eof)
}

/// `src` lexed in parts, one after another, each on its own, on all
/// threads: the same tokens as lexed at once, or none (lexed at once
/// then) when a part does not end where a top-level line ends, or has an
/// error (lexed at once, the first error is the one said).
///
/// A part begins at a line that begins with a letter, outside every brace
/// as a quick scan sees them (strings and comments left out): where a
/// top-level item begins. Lexing a part then is lexing the whole from
/// there, when the whole's lexer is there between tokens, outside every
/// bracket, after a line's end (its state then is only that): which is
/// checked of the part before, which ends there.
fn lex_in_parts(src: &str) -> Option<Vec<Token<'_>>> {
    let starts = item_lines(src);
    let want = (crate::par::threads() * 4).min(src.len() / (PAR_LEX / 4)).max(2);
    let step = src.len() / want;
    // (the parts: from a start to the next, each about `step` long)
    let mut parts: Vec<(usize, u32)> = vec![(0, 1)];
    for &(at, line) in &starts {
        if at >= parts.last().unwrap().0 + step {
            parts.push((at, line));
        }
    }
    if parts.len() < 2 {
        return None;
    }
    let clock = std::time::Instant::now();
    let lexed = crate::par::map(&parts, |k, &(start, line)| {
        let last = k + 1 == parts.len();
        let end = if last { src.len() } else { parts[k + 1].0 };
        let mut lx = Lexer { src, end, pos: start, line, col: 1, out: Vec::with_capacity((end - start) / 5 + 1), delims: Vec::new(), braces: Vec::new(), bits: Vec::new() };
        lx.lex_to_end().ok()?;
        // (it ends as the whole's lexer is between lines at the top level)
        let clean = lx.pos == end && lx.delims.is_empty() && lx.braces.is_empty() && lx.bits.is_empty();
        if !last && !(clean && lx.out.last().is_some_and(|t| t.tok == Tok::Newline && t.span.end == end) && lx.line == parts[k + 1].1) {
            return None;
        }
        if last {
            let here = lx.here();
            lx.out.push(Token { tok: Tok::Eof, span: here, text: "", space_before: true });
        }
        Some(lx.out)
    });
    let parts: Vec<Vec<Token<'_>>> = lexed.into_iter().collect::<Option<_>>()?;
    let lexed_at = clock.elapsed();
    // (moved into one list, each part on its own thread: a list of a few
    // million tokens is written as fast as it is lexed)
    let total = parts.iter().map(Vec::len).sum();
    let mut out: Vec<Token<'_>> = Vec::with_capacity(total);
    let mut room = &mut out.spare_capacity_mut()[..total];
    let mut pairs = Vec::with_capacity(parts.len());
    for p in parts {
        let (here, rest) = room.split_at_mut(p.len());
        room = rest;
        pairs.push((here, p));
    }
    crate::par::map_mut(&mut pairs, |_, (here, p)| {
        for (slot, t) in here.iter_mut().zip(std::mem::take(p)) {
            slot.write(t);
        }
    });
    let pairs_n = pairs.len();
    drop(pairs);
    // SAFETY: each of the first `total` elements was written just above
    unsafe { out.set_len(total) };
    if std::env::var_os("MIMIC_DEBUG_PHASES").is_some() {
        eprintln!("mimic:   lexed in {} parts {:.2} ms, moved {:.2} ms", pairs_n, lexed_at.as_secs_f64() * 1e3, clock.elapsed().as_secs_f64() * 1e3);
    }
    Some(out)
}

/// Where lines that may begin a top-level item begin (their first byte
/// and their line's number): a letter first, no bracket open before it as a
/// quick scan counts them, leaving out strings (`"…"`, `'…'`), character
/// literals and comments. Only a guess: [`lex_in_parts`] checks it.
///
/// None of those goes on past its line, so the scan of a stretch of whole
/// lines needs nothing from before it but the count of brackets open: the
/// file is scanned in stretches on all threads, each counting from 0, and
/// the counts carried from one to the next after.
fn item_lines(src: &str) -> Vec<(usize, u32)> {
    let b = src.as_bytes();
    let n = crate::par::threads().max(1) * 4;
    let mut cuts = vec![0];
    for k in 1..n {
        let at = b.len() * k / n;
        let next = memchr::memchr(b'\n', &b[at..]).map_or(b.len(), |i| at + i + 1);
        if next > *cuts.last().unwrap() && next < b.len() {
            cuts.push(next);
        }
    }
    cuts.push(b.len());
    let stretches: Vec<(usize, usize)> = cuts.windows(2).map(|w| (w[0], w[1])).collect();
    // each: (brackets opened less closed, its lines, the lines that may
    // begin an item with the count open before them, counted from 0)
    let scanned = crate::par::map(&stretches, |_, &(from, to)| {
        let mut out = Vec::new();
        let (mut i, mut depth, mut lines) = (from, 0i64, 0u32);
        while i < to {
            match b[i] {
                b'\n' => {
                    lines += 1;
                    if b.get(i + 1).is_some_and(|c| c.is_ascii_alphabetic()) {
                        out.push((i + 1, depth, lines));
                    }
                }
                b'{' | b'(' | b'[' => depth += 1,
                b'}' | b')' | b']' => depth -= 1,
                b'/' if b.get(i + 1) == Some(&b'/') => i = memchr::memchr(b'\n', &b[i..to]).map_or(to, |k| i + k) - 1,
                // (`⍝`)
                0xE2 if b[i..].starts_with("⍝".as_bytes()) => i = memchr::memchr(b'\n', &b[i..to]).map_or(to, |k| i + k) - 1,
                b'"' => {
                    i += 1;
                    while i < to && b[i] != b'"' && b[i] != b'\n' {
                        i += if b[i] == b'\\' && b.get(i + 1) != Some(&b'\n') { 2 } else { 1 };
                    }
                    if b.get(i) == Some(&b'\n') {
                        continue;
                    }
                }
                b'\'' => {
                    while i + 1 < to && b[i + 1] != b'\'' && b[i + 1] != b'\n' {
                        i += 1;
                    }
                    if b.get(i + 1) == Some(&b'\'') {
                        i += 1;
                    }
                }
                b'`' => {
                    if let Some(k) = b[i + 1..to].iter().take(12).position(|&c| c == b'`' || c == b'\n')
                        && b[i + 1 + k] == b'`'
                    {
                        i += k + 1;
                    }
                }
                _ => {}
            }
            i += 1;
        }
        (depth, lines, out)
    });
    let (mut depth, mut line) = (0i64, 1u32);
    let mut out = Vec::new();
    for (d, lines, found) in scanned {
        out.extend(found.into_iter().filter(|&(_, at, _)| depth + at == 0).map(|(i, _, l)| (i, line + l)));
        depth += d;
        line += lines;
    }
    out
}

struct Lexer<'a> {
    src: &'a str,
    /// where it stops (`src`'s end, or a part's: see [`lex_in_parts`])
    end: usize,
    pos: usize,
    line: u32,
    col: u32,
    out: Vec<Token<'a>>,
    /// The brackets open here, innermost last: true for a list written out
    /// (`[1 -1]`), false for an index, parentheses and braces
    delims: Vec<bool>,
    /// For each of `delims`: whether it is a brace (`{`), where a line
    /// ends a statement; in the others it does not
    braces: Vec<bool>,
    /// The binaries open here, innermost last: the depth of `delims` just
    /// inside each, and whether it was written `<<` (closed by `>>`)
    bits: Vec<(usize, bool)>,
}

pub(crate) fn keyword(w: &str) -> Option<Tok<'static>> {
    Some(match w {
        "module" => Tok::Module,
        "fn" => Tok::Fn,
        "let" => Tok::Let,
        "mut" => Tok::Mut,
        "pub" => Tok::Pub,
        "if" => Tok::If,
        "else" => Tok::Else,
        "return" => Tok::Return,
        "use" => Tok::Use,
        "as" => Tok::As,
        "extern" => Tok::Extern,
        "unsafe" => Tok::Unsafe,
        "trusted" => Tok::Trusted,
        "type" => Tok::Type,
        "match" => Tok::Match,
        "arms" => Tok::Arms,
        "with" => Tok::With,
        "true" => Tok::True,
        "false" => Tok::False,
        "and" => Tok::And,
        "or" => Tok::Or,
        "not" => Tok::Not,
        "div" => Tok::IntDiv,
        _ => return None,
    })
}

impl<'a> Lexer<'a> {
    fn peek(&self) -> Option<char> {
        self.src[self.pos..].chars().next()
    }
    fn peek2(&self) -> Option<char> {
        self.src[self.pos..].chars().nth(1)
    }
    /// After `+` `-` `×` `÷`: `=` (not `==`), `↩` or its digraph `\=`,
    /// making `+=` and the like.
    fn assign_follows(&self) -> bool {
        let rest = &self.src[self.pos..];
        (rest.starts_with('=') && !rest.starts_with("==")) || rest.starts_with('↩') || rest.starts_with("\\=")
    }

    /// At a `<<`: does a binary start here? Where an expression or a
    /// pattern starts: not after a value (a name, a literal, a closing
    /// bracket, a primitive), where it shifts, and not in `(<<)`, the shift
    /// as a value.
    fn bits_start(&self) -> bool {
        if self.src[self.pos..].trim_start_matches([' ', '\t']).starts_with(')') {
            return false;
        }
        // (inside parentheses or brackets a line does not end the
        // expression: `(a⏎ << 4)` shifts)
        let in_line = self.braces.last() == Some(&false);
        !self.out.iter().rev().find(|t| !(in_line && t.tok == Tok::Newline)).is_some_and(|t| {
            matches!(
                t.tok,
                Tok::Ident(_) | Tok::Int(_) | Tok::Float(_) | Tok::Complex(..) | Tok::Str(_) | Tok::Interp(_) | Tok::True | Tok::False
                    | Tok::RParen | Tok::RBracket | Tok::RBrace | Tok::BitsClose | Tok::Prim(_)
            )
        })
    }

    fn open_bits(&mut self, ascii: bool) -> Tok<'a> {
        self.delims.push(false);
        self.braces.push(false);
        self.bits.push((self.delims.len(), ascii));
        Tok::BitsOpen
    }

    fn close_bits(&mut self) -> Tok<'a> {
        self.bits.pop();
        self.delims.pop();
        self.braces.pop();
        Tok::BitsClose
    }

    fn eat_assign(&mut self) {
        if self.src[self.pos..].starts_with('\\') {
            self.bump();
        }
        self.bump();
    }

    fn bump(&mut self) -> Option<char> {
        let c = self.peek()?;
        self.pos += c.len_utf8();
        if c == '\n' {
            self.line += 1;
            self.col = 1;
        } else {
            self.col += 1;
        }
        Some(c)
    }
    fn here(&self) -> Span {
        Span { start: self.pos, end: self.pos, line: self.line, col: self.col }
    }

    fn run(mut self, eof: bool) -> Result<Vec<Token<'a>>, Diag> {
        self.lex_to_end()?;
        if eof {
            let end = self.here();
            self.out.push(Token { tok: Tok::Eof, span: end, text: "", space_before: true });
        }
        Ok(self.out)
    }

    /// The tokens to `end` (past it when the last one goes on after it).
    fn lex_to_end(&mut self) -> Result<(), Diag> {
        let mut space = true;
        loop {
            // whitespace and comments (on the bytes: none of them is part
            // of a longer character)
            let rest = self.src.as_bytes().get(self.pos..self.end).unwrap_or(&[]);
            match rest.first() {
                None => break,
                Some(b' ' | b'\t' | b'\r') => {
                    let n = rest.iter().take_while(|b| matches!(b, b' ' | b'\t' | b'\r')).count();
                    self.pos += n;
                    self.col += n as u32;
                    space = true;
                    continue;
                }
                Some(b'/') if rest.get(1) == Some(&b'/') => {
                    self.skip_line();
                    space = true;
                    continue;
                }
                Some(_) if rest.starts_with("⍝".as_bytes()) => {
                    self.skip_line();
                    space = true;
                    continue;
                }
                _ => {}
            }
            let start = self.here();
            let tok = self.token(start)?;
            let mut span = start;
            span.end = self.pos;
            let text = &self.src[start.start..self.pos];
            // Collapse runs of newlines into one token.
            if tok == Tok::Newline && matches!(self.out.last(), Some(t) if t.tok == Tok::Newline) {
                space = true;
                continue;
            }
            let is_nl = tok == Tok::Newline;
            self.out.push(Token { tok, span, text, space_before: space });
            space = is_nl;
        }
        Ok(())
    }

    /// To the end of the line (not past it).
    fn skip_line(&mut self) {
        let rest = &self.src[self.pos..];
        let n = memchr::memchr(b'\n', rest.as_bytes()).unwrap_or(rest.len());
        self.skip(n);
    }

    /// Past the next `n` bytes, which hold no line break.
    fn skip(&mut self, n: usize) {
        let s = &self.src[self.pos..self.pos + n];
        self.col += if s.is_ascii() { n } else { s.chars().count() } as u32;
        self.pos += n;
    }

    fn token(&mut self, start: Span) -> Result<Tok<'a>, Diag> {
        let c = self.bump().unwrap();
        let next = self.peek();
        let t = match c {
            '\n' => Tok::Newline,
            '(' => {
                self.delims.push(false);
                self.braces.push(false);
                Tok::LParen
            }
            '{' => {
                self.delims.push(false);
                self.braces.push(true);
                Tok::LBrace
            }
            // a `[` right after a name, `)`, `]` or `}` indexes; any other
            // starts a list written out
            '[' => {
                let index = self.out.last().is_some_and(|t| t.span.end == start.start && matches!(t.tok, Tok::Ident(_) | Tok::RParen | Tok::RBracket | Tok::RBrace | Tok::Str(_)));
                self.delims.push(!index);
                self.braces.push(false);
                Tok::LBracket
            }
            ')' | ']' | '}' => {
                self.delims.pop();
                self.braces.pop();
                while self.bits.last().is_some_and(|b| b.0 > self.delims.len()) {
                    self.bits.pop();
                }
                match c {
                    ')' => Tok::RParen,
                    ']' => Tok::RBracket,
                    _ => Tok::RBrace,
                }
            }
            // in a list written out, `-` after a space (or `[` or `,`) and
            // before a digit is a negative number: `[256 -1 255]` has three
            // elements, as it reads (`a - 1` and `a-1` still subtract)
            '-' if self.delims.last() == Some(&true)
                && next.is_some_and(|d| d.is_ascii_digit())
                && (self.src[..start.start].ends_with(char::is_whitespace) || self.out.last().is_some_and(|t| t.span.end == start.start && matches!(t.tok, Tok::LBracket | Tok::Comma))) =>
            {
                return self.number(start, true);
            }
            ',' => Tok::Comma,
            ';' => Tok::Semi,
            ':' if next == Some(':') => {
                self.bump();
                Tok::PathSep
            }
            ':' => Tok::Colon,
            '+' if next == Some('/') => {
                self.bump();
                Tok::Prim(Prim::Sum)
            }
            // `x += 1`: `+=` (and `-=` `×=` `÷=`), never before a second `=`
            '+' if self.assign_follows() => {
                self.eat_assign();
                Tok::AddAssign
            }
            '+' => Tok::Plus,
            '-' if next == Some('>') => {
                self.bump();
                Tok::Arrow
            }
            '-' if self.assign_follows() => {
                self.eat_assign();
                Tok::SubAssign
            }
            '-' => Tok::Minus,
            '*' | '×' if next == Some('/') => {
                self.bump();
                Tok::Prim(Prim::Product)
            }
            '*' | '×' if self.assign_follows() => {
                self.eat_assign();
                Tok::MulAssign
            }
            '/' | '÷' if self.assign_follows() => {
                self.eat_assign();
                Tok::DivAssign
            }
            '*' | '×' => Tok::Star,
            '/' | '÷' => Tok::Slash,
            '%' => Tok::Percent,
            '⫽' => Tok::IntDiv,
            '=' if next == Some('=') => {
                self.bump();
                Tok::EqEq
            }
            '=' if next == Some('>') => {
                self.bump();
                Tok::FatArrow
            }
            '=' => Tok::Assign,
            '!' if next == Some('=') => {
                self.bump();
                Tok::Ne
            }
            '<' if next == Some('<') => {
                self.bump();
                if self.bits_start() {
                    self.open_bits(true)
                } else {
                    Tok::Shl
                }
            }
            // `>>` (or the start of `>>>`) right inside a binary written
            // `<<`: its end (a shift there goes in parentheses)
            '>' if next == Some('>') && self.bits.last() == Some(&(self.delims.len(), true)) => {
                self.bump();
                self.close_bits()
            }
            '⟪' => self.open_bits(false),
            '⟫' => {
                if self.bits.last() != Some(&(self.delims.len(), false)) {
                    return Err(Diag::new(&C::UNEXPECTED_TOKEN, "`⟫` without its `⟪`", start));
                }
                self.close_bits()
            }
            '>' if next == Some('>') => {
                self.bump();
                if self.peek() == Some('>') {
                    self.bump();
                    Tok::UShr
                } else {
                    Tok::Shr
                }
            }
            '&' => Tok::Amp,
            '^' => Tok::Caret,
            '~' => Tok::Tilde,
            '<' if next == Some('=') => {
                self.bump();
                Tok::Le
            }
            '<' => Tok::Lt,
            '>' if next == Some('=') => {
                self.bump();
                Tok::Ge
            }
            '>' => Tok::Gt,
            '|' if next == Some('>') => {
                self.bump();
                Tok::Pipe
            }
            '|' => Tok::Bar,
            '.' => Tok::Dot,
            '≠' => Tok::Ne,
            '≤' => Tok::Le,
            '≥' => Tok::Ge,
            // `∧/` and `∨/`, the and and or reductions: `all` and `any`
            // (`same ▷ ∧/`: are all of these true?)
            '∧' | '∨' if self.peek() == Some('/') => {
                self.bump();
                Tok::Ident(if c == '∧' { "all" } else { "any" })
            }
            '∧' => Tok::And,
            '∨' => Tok::Or,
            '¬' => Tok::Not,
            '▷' => Tok::Pipe,
            '→' => Tok::Arrow,
            '⇒' => Tok::FatArrow,
            '←' => Tok::Bind,
            '↩' => Tok::Reassign,
            '§' => Tok::Module,
            // `⍬`, the empty list (`⍬[f64]`: of f64); the parser reads it
            '⍬' => Tok::Ident("⍬"),
            'ƒ' => Tok::Fn,
            // every keyword has a glyph (glyphs::SYNTAX_GLYPHS)
            '⇑' => Tok::Pub,
            '⇄' => Tok::Mut,
            '⍰' => Tok::If,
            '⋄' => Tok::Else,
            '⏎' => Tok::Return,
            '⇐' => Tok::Use,
            '≔' => Tok::As,
            '⌁' => Tok::Extern,
            '☡' => Tok::Unsafe,
            '✓' => Tok::Trusted,
            '⊡' => Tok::Type,
            '⊨' => Tok::Match,
            '⊕' => Tok::With,
            '●' => Tok::True,
            '○' => Tok::False,
            // words the parser reads in their place: a test block, a property
            // test's inputs (`⊢ "…" ∀ x: i64 { … }`), a C header
            '⊢' => Tok::Ident("test"),
            '∀' => Tok::Ident("for"),
            // loops (`⟳ i < n { … }`, `↯`)
            '⟳' => Tok::Ident("while"),
            '≝' => Tok::Ident("const"),
            '↯' => Tok::Ident("break"),
            '⎘' => Tok::Ident("include"),
            '⌈' | '⌊' => {
                if self.peek() == Some('/') {
                    self.bump();
                    Tok::Prim(if c == '⌈' { Prim::Maximum } else { Prim::Minimum })
                } else {
                    Tok::Prim(if c == '⌈' { Prim::Max } else { Prim::Min })
                }
            }
            // `#ff8800`: a color, its four bytes (`#` before anything but a
            // hex digit stays free)
            '#' if next.is_some_and(|d| d.is_ascii_hexdigit()) => {
                let rest = &self.src[self.pos..];
                let n = rest.chars().take_while(|c| c.is_ascii_alphanumeric() || *c == '_').count();
                let digits = &rest[..n];
                for _ in 0..n {
                    self.bump();
                }
                let mut span = start;
                span.end = self.pos;
                let bad = || Diag::new(&C::BAD_NUMBER, format!("`#{digits}` is not a color: a color is `#rgb`, `#rgba`, `#rrggbb` or `#rrggbbaa`, in hex digits"), span);
                if !digits.chars().all(|c| c.is_ascii_hexdigit()) {
                    return Err(bad());
                }
                let h = |i: usize, w: usize| u8::from_str_radix(&digits[i..i + w], 16).unwrap_or(0) * if w == 1 { 17 } else { 1 };
                let c = match n {
                    3 => [h(0, 1), h(1, 1), h(2, 1), 255],
                    4 => [h(0, 1), h(1, 1), h(2, 1), h(3, 1)],
                    6 => [h(0, 2), h(2, 2), h(4, 2), 255],
                    8 => [h(0, 2), h(2, 2), h(4, 2), h(6, 2)],
                    _ => return Err(bad()),
                };
                Tok::Color(c)
            }
            // `a`: a character's code, a number (97): text code compares and
            // computes with it without making a one-letter string
            '`' => {
                let c = match self.bump() {
                    None | Some('\n') | Some('`') => return Err(Diag::new(&C::BAD_NUMBER, "a character literal holds one character: `a`, `\\n`", start)),
                    Some('\\') => match self.bump() {
                        Some('n') => '\n',
                        Some('t') => '\t',
                        Some('r') => '\r',
                        Some('0') => '\0',
                        Some(e @ ('\\' | '`' | '\'' | '"')) => e,
                        Some('x') => {
                            let h: String = (0..2).filter_map(|_| self.bump()).collect();
                            match u8::from_str_radix(&h, 16) {
                                Ok(v) if h.len() == 2 => v as char,
                                _ => return Err(Diag::new(&C::UNKNOWN_ESCAPE, "`\\x` takes two hex digits, as in `\\x1b`", start)),
                            }
                        }
                        Some('u') if self.peek() == Some('{') => {
                            self.bump();
                            let mut h = String::new();
                            while let Some(d) = self.bump() {
                                if d == '}' {
                                    break;
                                }
                                h.push(d);
                            }
                            match u32::from_str_radix(&h, 16).ok().and_then(char::from_u32) {
                                Some(c) => c,
                                None => return Err(Diag::new(&C::UNKNOWN_ESCAPE, "`\\u{…}` takes a code point in hex, as in `\\u{e9}`", start)),
                            }
                        }
                        _ => return Err(Diag::new(&C::UNKNOWN_ESCAPE, "escapes in a character literal: \\n \\t \\r \\0 \\\\ \\` \\x1b \\u{e9}", start)),
                    },
                    Some(c) => c,
                };
                if self.bump() != Some('`') {
                    return Err(Diag::new(&C::BAD_NUMBER, "a character literal holds one character and ends with `: `a`", start));
                }
                Tok::Int(c as i64)
            }
            '"' => self.string(start)?,
            // 'raw text': no interpolation, no escapes (JSON, regexes, Windows paths)
            '\'' => {
                let from = self.pos;
                loop {
                    match self.bump() {
                        None | Some('\n') => return Err(Diag::new(&C::UNTERMINATED_STRING, "unterminated raw string ('…')", start)),
                        Some('\'') => break,
                        Some(_) => {}
                    }
                }
                Tok::Str(Cow::Borrowed(&self.src[from..self.pos - 1]))
            }
            '\\' => {
                let d = self.bump().ok_or_else(|| Diag::new(&C::UNKNOWN_DIGRAPH, "dangling `\\`", start))?;
                let key = format!("\\{d}");
                let g = glyphs::digraph(&key)
                    .ok_or_else(|| Diag::new(&C::UNKNOWN_DIGRAPH, format!("unknown digraph `{key}` (run `mimic glyphs`)"), start))?;
                // Re-lex the glyph it stands for. ⌈/ and ⌊/ digraphs already include the slash.
                return Ok(match g {
                    "⟪" => self.open_bits(false),
                    "⟫" if self.bits.last() == Some(&(self.delims.len(), false)) => self.close_bits(),
                    "⟫" => return Err(Diag::new(&C::UNEXPECTED_TOKEN, "`\\)` (`⟫`) without its `⟪`", start)),
                    "⌈/" => Tok::Prim(Prim::Maximum),
                    "⌊/" => Tok::Prim(Prim::Minimum),
                    _ => {
                        let sub = lex(g).map_err(|_| Diag::new(&C::UNKNOWN_DIGRAPH, "bad digraph", start))?;
                        sub[0].tok.clone()
                    }
                });
            }
            '¯' => {
                if self.peek().is_some_and(|c| c.is_ascii_digit()) {
                    return self.number(start, true);
                }
                return Err(Diag::new(&C::BAD_NUMBER, "`¯` (high minus) must be followed by a number", start));
            }
            c if c.is_ascii_digit() => {
                self.pos = start.start;
                self.line = start.line;
                self.col = start.col;
                return self.number(start, false);
            }
            c if c.is_alphabetic() || c == '_' => {
                // ASCII a byte at a time; another letter a character at a time
                loop {
                    let rest = &self.src.as_bytes()[self.pos..];
                    let n = rest.iter().take_while(|b| b.is_ascii_alphanumeric() || **b == b'_').count();
                    self.pos += n;
                    self.col += n as u32;
                    match self.peek() {
                        Some(c) if !c.is_ascii() && c.is_alphanumeric() => {
                            self.bump();
                        }
                        _ => break,
                    }
                }
                let w = &self.src[start.start..self.pos];
                // Where only a name can stand, any word is one: after `::`
                // (`c::div`), after `.` (`t.type`), after `fn`, and before a
                // single `:` (a field: `{ type: 1 }`). C names keep their
                // spelling under `c::` that way.
                let rest = self.src[self.pos..].trim_start_matches([' ', '\t']);
                let name_only = matches!(self.out.last().map(|t| &t.tok), Some(Tok::PathSep | Tok::Dot | Tok::Fn))
                    || (rest.starts_with(':') && !rest.starts_with("::") && !matches!(w, "true" | "false"));
                if name_only {
                    Tok::Ident(w)
                } else if let Some(k) = keyword(w) {
                    k
                } else if let Some(p) = Prim::from_word(w) {
                    Tok::Prim(p)
                } else {
                    Tok::Ident(w)
                }
            }
            '⋔' => Tok::Arms,
            // `xs ∘.× ys`: the outer product, one glyph of two characters
            '∘' if next == Some('.') => {
                self.bump();
                Tok::Prim(Prim::Outer)
            }
            other => {
                if let Some(p) = Prim::from_glyph(other) {
                    Tok::Prim(p)
                } else {
                    return Err(Diag::new(&C::UNEXPECTED_CHAR, format!("unexpected character `{other}`"), start));
                }
            }
        };
        Ok(t)
    }

    fn number(&mut self, start: Span, negative: bool) -> Result<Tok<'a>, Diag> {
        // 0xFF, 0b1010, 0o17 (underscores allowed); the full 64-bit pattern is
        // accepted, so 0xFFFF_FFFF_FFFF_FFFF is -1
        if self.peek() == Some('0')
            && let Some(radix) = match self.peek2() {
                Some('x' | 'X') => Some(16),
                Some('b' | 'B') => Some(2),
                Some('o' | 'O') => Some(8),
                _ => None,
            }
        {
            self.bump();
            self.bump();
            let ds = self.pos;
            while self.peek().is_some_and(|c| c.is_ascii_alphanumeric() || c == '_') {
                self.bump();
            }
            let mut span = start;
            span.end = self.pos;
            let text: String = self.src[ds..self.pos].chars().filter(|c| *c != '_').collect();
            let v = u64::from_str_radix(&text, radix).map_err(|_| {
                let what = match radix {
                    16 => "hexadecimal",
                    2 => "binary",
                    _ => "octal",
                };
                Diag::new(&C::BAD_NUMBER, format!("invalid {what} literal (at most 64 bits)"), span)
            })? as i64;
            return Ok(Tok::Int(if negative { v.wrapping_neg() } else { v }));
        }
        let digits_start = self.pos;
        let mut is_float = false;
        while let Some(c) = self.peek() {
            if c.is_ascii_digit() || c == '_' {
                self.bump();
            } else if c == '.' && !is_float && self.peek2().is_some_and(|d| d.is_ascii_digit()) {
                is_float = true;
                self.bump();
            } else if (c == 'e' || c == 'E')
                && (self.peek2().is_some_and(|d| d.is_ascii_digit() || d == '-' || d == '+'))
            {
                is_float = true;
                self.bump();
                if matches!(self.peek(), Some('-' | '+')) {
                    self.bump();
                }
            } else {
                break;
            }
        }
        let text: String = self.src[digits_start..self.pos].chars().filter(|c| *c != '_').collect();
        // duration literals: 2s, 500ms, 1.5min, 10us, 3h → i64 nanoseconds
        let rest = &self.src[self.pos..];
        let unit_len = rest.chars().take_while(|c| c.is_ascii_alphabetic()).count();
        let unit = &rest[..unit_len];
        let scale: Option<f64> = match unit {
            "ns" => Some(1.0),
            "us" => Some(1e3),
            "ms" => Some(1e6),
            "s" => Some(1e9),
            "min" => Some(60e9),
            "h" => Some(3600e9),
            _ => None,
        };
        // an angle: `90deg`, the f64 in radians
        if unit == "deg" {
            for _ in 0..unit_len {
                self.bump();
            }
            let mut span = start;
            span.end = self.pos;
            let v: f64 = text.parse().map_err(|_| Diag::new(&C::BAD_NUMBER, "invalid angle", span))?;
            let r = v.to_radians();
            return Ok(Tok::Float(if negative { -r } else { r }));
        }
        if let Some(sc) = scale {
            for _ in 0..unit_len {
                self.bump();
            }
            let mut span = start;
            span.end = self.pos;
            let v: f64 = text.parse().map_err(|_| Diag::new(&C::BAD_NUMBER, "invalid duration", span))?;
            let ns = (v * sc).round();
            return Ok(Tok::Int((if negative { -ns } else { ns }) as i64));
        }
        let mut span = start;
        span.end = self.pos;
        // a complex number: `3j4`, `¯2j0.5`, `0j¯1` (the imaginary part after `j`)
        if self.peek() == Some('j') && self.peek2().is_some_and(|d| d.is_ascii_digit() || d == '¯') {
            let re: f64 = text.parse().map_err(|_| Diag::new(&C::BAD_NUMBER, "invalid complex literal", span))?;
            self.bump();
            let neg = self.peek() == Some('¯');
            if neg {
                self.bump();
            }
            let at = Span { start: self.pos, ..span };
            let im = self.number(at, neg)?;
            let plain = self.src[at.start..self.pos].chars().all(|c| c.is_ascii_digit() || matches!(c, '.' | '_' | 'e' | 'E' | '+' | '-'));
            let im = match im {
                Tok::Int(v) if plain => v as f64,
                Tok::Float(v) if plain => v,
                _ => {
                    span.end = self.pos;
                    return Err(Diag::new(&C::BAD_NUMBER, "invalid complex literal: write it as `3j4`, `¯2j0.5` or `0j¯1`", span));
                }
            };
            return Ok(Tok::Complex(if negative { -re } else { re }, im));
        }
        if is_float {
            let v: f64 = text.parse().map_err(|_| Diag::new(&C::BAD_NUMBER, "invalid float literal", span))?;
            Ok(Tok::Float(if negative { -v } else { v }))
        } else {
            let v: i64 = text.parse().map_err(|_| Diag::new(&C::BAD_NUMBER, "integer literal out of range for i64", span))?;
            Ok(Tok::Int(if negative { -v } else { v }))
        }
    }

    fn string(&mut self, start: Span) -> Result<Tok<'a>, Diag> {
        // a string without escapes or `{…}` is its source text
        let rest = &self.src[self.pos..];
        if let Some(n) = memchr::memchr3(b'"', b'\\', b'{', rest.as_bytes())
            && rest.as_bytes()[n] == b'"'
            && memchr::memchr(b'\n', &rest.as_bytes()[..n]).is_none()
        {
            let text = &rest[..n];
            self.skip(n + 1);
            return Ok(Tok::Str(Cow::Borrowed(text)));
        }
        let mut s = String::new();
        let mut parts: Vec<StrPart> = Vec::new();
        loop {
            match self.bump() {
                None | Some('\n') => return Err(Diag::new(&C::UNTERMINATED_STRING, "unterminated string literal", start)),
                Some('"') => break,
                Some('{') => {
                    // `{expression}` inside a string: capture its source text
                    if !s.is_empty() {
                        parts.push(StrPart::Text(std::mem::take(&mut s)));
                    }
                    let mut depth = 1;
                    let mut code = String::new();
                    loop {
                        match self.bump() {
                            None | Some('\n') => return Err(Diag::new(&C::UNTERMINATED_STRING, "unterminated `{` in string literal", start)),
                            Some('{') => {
                                depth += 1;
                                code.push('{');
                            }
                            Some('}') => {
                                depth -= 1;
                                if depth == 0 {
                                    break;
                                }
                                code.push('}');
                            }
                            Some(c) => code.push(c),
                        }
                    }
                    parts.push(StrPart::Code(code));
                }
                Some('\\') => {
                    let e = self.bump().ok_or_else(|| Diag::new(&C::UNTERMINATED_STRING, "unterminated string literal", start))?;
                    s.push(match e {
                        '{' => '{',
                        '}' => '}',
                        'n' => '\n',
                        't' => '\t',
                        'r' => '\r',
                        // `\0` alone is NUL; `\033` (C's octal) would silently mean NUL then "33"
                        '0' if self.peek().is_some_and(|c| c.is_ascii_digit()) => {
                            return Err(Diag::new(&C::UNKNOWN_ESCAPE, "octal escapes do not exist: write `\\x1b` (two hex digits) or `\\u{1b}`", self.here()));
                        }
                        '0' => '\0',
                        '\\' => '\\',
                        '"' => '"',
                        // `\x1b`: a character by two hex digits (ASCII, 00 to 7f)
                        'x' => {
                            let mut v = 0u32;
                            for _ in 0..2 {
                                let d = self.bump().and_then(|c| c.to_digit(16)).ok_or_else(|| {
                                    Diag::new(&C::UNKNOWN_ESCAPE, "`\\x` takes two hex digits, as in `\\x1b`", self.here())
                                })?;
                                v = v * 16 + d;
                            }
                            if v > 0x7f {
                                return Err(Diag::new(&C::UNKNOWN_ESCAPE, format!("`\\x{v:02x}` is not ASCII: write the character as `\\u{{{v:x}}}`"), self.here()));
                            }
                            char::from_u32(v).unwrap()
                        }
                        // `\u{1F600}`: any Unicode character by its code point
                        'u' => {
                            if self.bump() != Some('{') {
                                return Err(Diag::new(&C::UNKNOWN_ESCAPE, "`\\u` takes a code point in braces, as in `\\u{1F600}`", self.here()));
                            }
                            let mut v = 0u32;
                            let mut n = 0;
                            loop {
                                match self.bump() {
                                    Some('}') if n > 0 => break,
                                    Some(c) if c.is_ascii_hexdigit() && n < 6 => {
                                        v = v * 16 + c.to_digit(16).unwrap();
                                        n += 1;
                                    }
                                    _ => return Err(Diag::new(&C::UNKNOWN_ESCAPE, "`\\u{…}` takes 1 to 6 hex digits, as in `\\u{1F600}`", self.here())),
                                }
                            }
                            char::from_u32(v).ok_or_else(|| Diag::new(&C::UNKNOWN_ESCAPE, format!("`\\u{{{v:x}}}` is not a Unicode character"), self.here()))?
                        }
                        other => return Err(Diag::new(&C::UNKNOWN_ESCAPE, format!("unknown escape `\\{other}` (escapes: \\n \\t \\r \\0 \\\\ \\\" \\{{ \\}} \\x1b \\u{{1F600}})"), self.here())),
                    });
                }
                Some(c) => s.push(c),
            }
        }
        if parts.is_empty() {
            return Ok(Tok::Str(Cow::Owned(s)));
        }
        if !s.is_empty() {
            parts.push(StrPart::Text(s));
        }
        Ok(Tok::Interp(parts))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tempdebug_time() {
        let Ok(f) = std::env::var("MIMIC_LEX_FILE") else { return };
        let src = std::fs::read_to_string(f).unwrap();
        for n in [1, 8, 1, 8] {
            let c = std::time::Instant::now();
            let t = crate::par::with_threads(n, || crate::par::with_parallel_infer(true, || lex(&src).unwrap()));
            let a = c.elapsed();
            let starts = crate::par::with_threads(n, || { let c = std::time::Instant::now(); let s = item_lines(&src); (s.len(), c.elapsed()) });
            drop(t);
            eprintln!("threads {n}: lex {:?} (scan {:?}), dropped after {:?}", a, starts.1, c.elapsed());
        }
    }

    /// A long source lexed in parts on several threads: the same tokens
    /// (kinds, spans, texts, spacing) as lexed at once, and the same error.
    #[test]
    fn lexed_in_parts_alike() {
        let show = |src: &str, n: usize| crate::par::with_threads(n, || crate::par::with_parallel_infer(n > 1, || format!("{:?}", lex(src).map_err(|d| (d.msg, d.span)))));
        let mut src = String::from("module main\n\n");
        for i in 0..3000 {
            src.push_str(&format!(
                "module m{i} {{\nfn f(a: i64) -> i64 {{\n    // {{ a comment\n    let s = \"{{a}} }} \\\" x\"\n    let r = 'raw {{ text'\n    let c = `{{`\n    [1 -2, a] ⍝ {{\n}}\n\n\n}}\ntype T{i} = {{ x: i64 }}\n"
            ));
        }
        assert!(src.len() >= PAR_LEX);
        let one = show(&src, 1);
        assert!(one.starts_with("Ok"));
        assert!(lex_in_parts(&src).is_some_and(|t| format!("{:?}", Ok::<_, ()>(t)) == format!("{:?}", lex_part(&src, 0, src.len(), 1, true).map_err(|_| ()))));
        assert_eq!(one, show(&src, 4));
        // an error in the middle: the same error
        let bad = src.replacen("let r = 'raw { text'", "let r = 'raw { text", 1700);
        let one = show(&bad, 1);
        assert!(one.starts_with("Err"), "{}", &one[..one.len().min(200)]);
        assert_eq!(one, show(&bad, 4));
    }

    fn toks(s: &str) -> Vec<Tok<'_>> {
        lex(s).unwrap().into_iter().map(|t| t.tok).collect()
    }

    #[test]
    fn spans_count_characters() {
        // the byte-at-a-time paths (spaces, comments, names, plain strings)
        // keep lines and columns in characters, as the rest does
        let src = "§ m ⍝ é ⍳\n  x ← \"é{a}\" + 'ü' ⍝ end\n\tnaïve_1 ← \"plain é\" // ü\ny\t\"\\\"\"";
        for t in lex(src).unwrap() {
            let line_start = src[..t.span.start].rfind('\n').map_or(0, |i| i + 1);
            assert_eq!(t.span.line as usize, src[..t.span.start].matches('\n').count() + 1, "{t:?}");
            assert_eq!(t.span.col as usize, src[line_start..t.span.start].chars().count() + 1, "{t:?}");
        }
        assert!(toks(src).contains(&Tok::Ident("naïve_1")));
    }

    #[test]
    fn character_literals() {
        assert_eq!(toks("`a`"), vec![Tok::Int(97), Tok::Eof]);
        assert_eq!(toks("`\\n` `\\`` `\\x1b` `é` `\\u{1F600}`"), vec![Tok::Int(10), Tok::Int(96), Tok::Int(27), Tok::Int(233), Tok::Int(0x1F600), Tok::Eof]);
        for bad in ["``", "`ab`", "`a", "`\\q`"] {
            assert!(lex(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn negatives_in_lists() {
        // a list written out: `-` after a space and before a digit is a sign
        assert_eq!(toks("[256 -1 255]"), toks("[256 ¯1 255]"));
        assert_eq!(toks("[-1 -2.5e-3]"), toks("[¯1 ¯2.5e-3]"));
        assert_eq!(toks("[1, -2]"), toks("[1, ¯2]"));
        // everywhere else it subtracts: an index, spaced both sides, no
        // space, inside parentheses in a list, outside lists
        for src in ["xs[n -1]", "[a - 1]", "[a-1]", "[(a -1)]", "f(a -1)", "a -1", "m[i][j -1]"] {
            assert!(toks(src).contains(&Tok::Minus), "{src}");
        }
    }

    #[test]
    fn every_keyword_has_a_glyph() {
        // each keyword's glyph and digraph lex to the keyword itself
        for (g, w) in [("x +↩ 1", "x += 1"), ("x -↩ 1", "x -= 1"), ("x ×↩ 2", "x *= 2"), ("x ÷↩ 2", "x /= 2"), ("x +\\= 1", "x += 1")] {
            assert_eq!(toks(g), toks(w), "{g}");
        }
        assert!(toks("a += b").contains(&Tok::AddAssign));
        assert!(!toks("a + == b").contains(&Tok::AddAssign));
        let keywords = ["module", "fn", "pub", "mut", "if", "else", "return", "use", "as", "extern", "unsafe", "trusted", "type", "match", "with", "true", "false", "and", "or", "not", "div", "arms", "test", "for", "include", "while", "break", "const"];
        for w in keywords {
            let g = crate::glyphs::SYNTAX_GLYPHS.iter().find(|g| g.word == w).unwrap_or_else(|| panic!("`{w}` has no glyph"));
            assert_eq!(toks(g.glyph), toks(w), "{} for {w}", g.glyph);
            if let Some(d) = g.digraph {
                assert_eq!(toks(d), toks(w), "{d} for {w}");
            }
        }
    }

    #[test]
    fn bits_open_where_a_value_starts() {
        use Tok::*;
        // where an expression or a pattern starts, `<<` opens a binary and
        // `>>` at its own depth closes it
        assert_eq!(toks("<<a: 4>>"), toks("⟪a: 4⟫"));
        assert_eq!(toks("\\(a: 4\\)"), toks("⟪a: 4⟫"));
        assert_eq!(toks("x = <<a: 8>>")[2], BitsOpen);
        assert_eq!(toks("f(<<1, 2>>)")[2], BitsOpen);
        assert_eq!(toks("match d { <<a: 8>> => a }")[3], BitsOpen);
        // after a value it shifts, and `(<<)` is the shift as a value
        assert!(toks("a << b >> c").contains(&Shl) && toks("a << b >> c").contains(&Shr));
        assert!(toks("xs[i] << 2").contains(&Shl));
        assert_eq!(toks("(<<)")[1], Shl);
        assert_eq!(toks("[a <<b]")[2], Shl);
        // a shift inside goes in parentheses; `>>>>` closes two
        let t = toks("<<(x >> 4): 4, b: <<c: 8>>>>");
        assert!(t.contains(&Shr));
        assert_eq!(t.iter().filter(|t| **t == BitsClose).count(), 2);
        // after the binary, `>>` shifts again
        let t = toks("<<a: 8>> >> 1");
        assert_eq!(t[t.len() - 3], Shr);
        // inside `⟪ ⟫`, `>>` is a shift
        assert!(toks("⟪x >> 4: 4⟫").contains(&Shr));
        assert!(lex("a ⟫").is_err());
    }

    #[test]
    fn string_escapes() {
        assert_eq!(toks(r#""\x1b[0m""#), vec![Tok::Str("\u{1b}[0m".into()), Tok::Eof]);
        assert_eq!(toks(r#""\u{48}\u{1F600}\x41\0""#), vec![Tok::Str("H\u{1F600}A\0".into()), Tok::Eof]);
        // never silently misread: C's octal, short or non-ASCII \x, bad \u
        for bad in [r#""\033""#, r#""\x9""#, r#""\xff""#, r#""\u{110000}""#, r#""\u41""#, r#""\u{}""#, r#""\q""#] {
            assert!(lex(bad).is_err(), "{bad} should not lex");
        }
    }

    #[test]
    fn glyphs_and_words_lex_identically() {
        assert_eq!(toks("⍳ 10 ▷ ⌽ ▷ +/"), toks("iota 10 |> reverse |> sum"));
        assert_eq!(toks("xs ↑ 3 ¨ f"), toks("xs take 3 each f"));
        assert_eq!(toks("a × b ÷ c ≠ d"), toks("a * b / c != d"));
        assert_eq!(toks("§ main"), toks("module main"));
        assert_eq!(toks("\\i 3 \\> \\o"), toks("⍳ 3 ▷ ⌽"));
        assert_eq!(toks("xs ×/"), toks("xs product"));
        assert_eq!(toks("a ⫽ b ⌈ c ⌊ d ‥ e ∣"), toks("a div b max c min d range e abs"));
    }

    #[test]
    fn array_core_glyphs() {
        // every primitive's glyph, word and digraph lex to the same token
        for p in crate::glyphs::PRIMS {
            assert_eq!(toks(p.glyph), toks(p.word), "{} and {}", p.glyph, p.word);
            if let Some(d) = p.digraph {
                assert_eq!(toks(d), toks(p.word), "{d} and {}", p.word);
            }
        }
        assert_eq!(toks("xs ∘.× ys"), toks("xs outer_product * ys"));
        assert_eq!(toks("a +∙× b"), toks("a + inner_product × b"));
        assert_eq!(toks("x ∊ xs"), toks("x in xs"));
        assert!(lex("a ∘ b").is_err());
    }

    #[test]
    fn complex_numbers() {
        assert_eq!(toks("3j4 ¯2j0.5 0j¯1 1.5e2j1"), vec![Tok::Complex(3.0, 4.0), Tok::Complex(-2.0, 0.5), Tok::Complex(0.0, -1.0), Tok::Complex(150.0, 1.0), Tok::Eof]);
        // colors (`#rgb`, `#rgba`, `#rrggbb`, `#rrggbbaa`) and angles
        assert_eq!(toks("#ff8800 #F80 #f808 #ff880080"), vec![Tok::Color([255, 136, 0, 255]), Tok::Color([255, 136, 0, 255]), Tok::Color([255, 136, 0, 136]), Tok::Color([255, 136, 0, 128]), Tok::Eof]);
        assert!(lex("#ff88").is_ok() && lex("#ff888").is_err() && lex("#ff880g").is_err() && lex("#12345678a").is_err());
        assert_eq!(toks("180deg"), vec![Tok::Float(std::f64::consts::PI), Tok::Eof]);
        // `j` not followed by a number is a name after a number, as before
        assert_eq!(toks("3 j"), vec![Tok::Int(3), Tok::Ident("j"), Tok::Eof]);
        assert!(lex("3j4s").is_err());
        assert!(lex("3j0x10").is_err());
    }

    #[test]
    fn numbers() {
        assert_eq!(toks("¯3 2.5 1_000 1e3"), vec![Tok::Int(-3), Tok::Float(2.5), Tok::Int(1000), Tok::Float(1000.0), Tok::Eof]);
        assert_eq!(toks("2s 500ms 1.5min"), vec![Tok::Int(2_000_000_000), Tok::Int(500_000_000), Tok::Int(90_000_000_000), Tok::Eof]);
        assert_eq!(toks("0xFF 0b1010 0o17 0xFFFF_FFFF_FFFF_FFFF ¯0x10"), vec![Tok::Int(255), Tok::Int(10), Tok::Int(15), Tok::Int(-1), Tok::Int(-16), Tok::Eof]);
        assert!(lex("0x1_0000_0000_0000_0000").is_err());
        assert!(lex("0b102").is_err());
    }

    #[test]
    fn raw_strings() {
        assert_eq!(toks(r#"'{"a": "\n"}'"#), vec![Tok::Str(r#"{"a": "\n"}"#.into()), Tok::Eof]);
        assert!(lex("'open").is_err());
    }

    #[test]
    fn bitwise_operators() {
        assert_eq!(
            toks("a & b | c ^ ~d << e >> f >>> g"),
            vec![
                Tok::Ident("a"), Tok::Amp, Tok::Ident("b"), Tok::Bar, Tok::Ident("c"), Tok::Caret,
                Tok::Tilde, Tok::Ident("d"), Tok::Shl, Tok::Ident("e"), Tok::Shr, Tok::Ident("f"),
                Tok::UShr, Tok::Ident("g"), Tok::Eof
            ]
        );
        assert_eq!(toks("a <= b >= c"), vec![Tok::Ident("a"), Tok::Le, Tok::Ident("b"), Tok::Ge, Tok::Ident("c"), Tok::Eof]);
    }

    #[test]
    fn comments_and_newlines() {
        assert_eq!(toks("a // c\n\n⍝ x\nb"), vec![Tok::Ident("a"), Tok::Newline, Tok::Ident("b"), Tok::Eof]);
    }
}

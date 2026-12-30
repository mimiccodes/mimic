//! `mimic fmt`: words or glyphs, indentation, whitespace.
//!
//! The formatter works on the source text, guided by the tokens: comments
//! and the program's own line breaks stay as they are. It
//!
//! - writes primitives and operators as words (`iota`, `each`, `|>`,
//!   `!=`, `and`) or, with `glyphs`, as glyphs (`⍳`, `¨`, `▷`, `≠`, `∧`);
//! - indents every line by its nesting depth (4 spaces a level);
//! - removes trailing spaces, keeps at most one blank line in a row, and
//!   ends the file with one newline.
//!
//! Glyphs and words lex to the same tokens, so the result is checked: it
//! must lex to exactly the tokens of the original, or nothing is changed.

use crate::glyphs::PRIMS;
use crate::lexer::{Tok, Token, lex};
use crate::{Diag, codes};

/// Syntax glyphs written as one word or operator (and back): glyph, word.
/// (`←`, `↩` and `⍝` are written by [`statements`] and [`comments`]: `←`
/// takes a `let` away, `↩` is the `=` of a reassignment only; `¯` is part
/// of a number and stays as written.)
const SYNTAX: &[(&str, &str)] = &[
    ("§", "module"),
    ("ƒ", "fn"),
    ("▷", "|>"),
    ("→", "->"),
    ("⇒", "=>"),
    ("×", "*"),
    ("÷", "/"),
    ("⫽", "div"),
    ("≠", "!="),
    ("≤", "<="),
    ("≥", ">="),
    ("∧", "and"),
    ("∨", "or"),
    ("¬", "not"),
    ("⋔", "arms"),
    ("⇑", "pub"),
    ("⇄", "mut"),
    ("⍰", "if"),
    ("⋄", "else"),
    ("⏎", "return"),
    ("⇐", "use"),
    ("≔", "as"),
    ("⌁", "extern"),
    ("☡", "unsafe"),
    ("✓", "trusted"),
    ("⊡", "type"),
    ("⊨", "match"),
    ("⊕", "with"),
    ("●", "true"),
    ("○", "false"),
    ("⊢", "test"),
    ("∀", "for"),
    ("⟳", "while"),
    ("↯", "break"),
    ("⎘", "include"),
];

/// Glyphs of keywords: `mimic fmt --glyphs` leaves their words as they
/// are. (`module` and `fn` are not among them: `§` and `ƒ`, as `←`, `↩` and
/// `⍝`, are the syntax glyphs a file in glyphs is written with.)
const KEYWORD_GLYPHS: &[&str] = &["⇑", "⇄", "⍰", "⋄", "⏎", "⇐", "≔", "⌁", "☡", "✓", "⊡", "⊨", "⊕", "●", "○", "⊢", "∀", "⎘", "⟳", "↯"];

/// The text a token is written as in the chosen form, if it changes.
fn respell(t: &Token, glyphs: bool, keep_bits: bool) -> Option<&'static str> {
    if let Tok::Prim(p) = &t.tok {
        let info = PRIMS.iter().find(|i| i.prim == *p)?;
        let want = if glyphs { info.glyph } else { info.word };
        return (t.text != want).then_some(want);
    }
    // `x ↩ 1` / `x = 1` (the `=` of a reassignment: [`statements`]), and
    // `+=` / `+↩`, the same token in both forms
    let compound = match t.tok {
        Tok::Reassign if !glyphs => Some("="),
        Tok::Reassign => Some("↩"),
        Tok::AddAssign => Some(if glyphs { "+↩" } else { "+=" }),
        Tok::SubAssign => Some(if glyphs { "-↩" } else { "-=" }),
        Tok::MulAssign => Some(if glyphs { "×↩" } else { "*=" }),
        Tok::DivAssign => Some(if glyphs { "÷↩" } else { "/=" }),
        _ => None,
    };
    if let Some(c) = compound {
        return (t.text != c).then_some(c);
    }
    // `module` and `fn` by their token (a digraph, `\S`, too)
    let kw = match t.tok {
        Tok::Module => Some(("§", "module")),
        Tok::Fn => Some(("ƒ", "fn")),
        // a binary: `⟪…⟫` / `<<…>>` (kept as written where `<<` would read
        // as a shift: `[a ⟪b⟫]`, `≢ ⟪…⟫`, or a shift inside)
        Tok::BitsOpen | Tok::BitsClose if keep_bits => None,
        Tok::BitsOpen => Some(("⟪", "<<")),
        Tok::BitsClose => Some(("⟫", ">>")),
        _ => None,
    };
    if let Some((g, w)) = kw {
        let want = if glyphs { g } else { w };
        return (t.text != want).then_some(want);
    }
    if glyphs {
        // (keywords keep their words: `if`, `match`…; glyphs are for
        // primitives, operators and the syntax glyphs. Back to words,
        // every glyph is written as its word.)
        let (g, _) = SYNTAX.iter().find(|(g, w)| *w == t.text && !KEYWORD_GLYPHS.contains(g))?;
        // `*` and `/` are words in other places too (`*/`): only operators
        let op = !matches!(t.tok, Tok::Ident(_));
        return op.then_some(g);
    }
    let (_, w) = SYNTAX.iter().find(|(g, _)| *g == t.text)?;
    Some(w)
}

fn wordy(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// Format a whole file. `Err` when it does not lex (or, which would be a
/// bug, when the result would not mean the same).
/// [`format`] a file, after checking that it parses: a file that does not
/// is left as it is, and the parse error comes back, as `gofmt` and
/// `rustfmt` do (respelling `/` beside a glyph the lexer misread would
/// otherwise change code its author never wrote). `name` is the file's
/// name: `mim.mim` and `build.mim` are a project's configuration.
pub fn format_file(name: &str, src: &str, glyphs: bool) -> Result<String, Diag> {
    let config = matches!(name, "mim.mim" | "build.mim");
    if config {
        crate::config::parse(src)?;
    } else {
        crate::parser::parse_file(src)?;
    }
    let out = format_as(src, glyphs, !config)?;
    // (the statements' `let`s and `=`s respelled: still a program)
    let parsed = if config { crate::config::parse(&out).map(|_| ()) } else { crate::parser::parse_file(&out).map(|_| ()) };
    if parsed.is_err() {
        return Err(changed_meaning());
    }
    Ok(out)
}

fn changed_meaning() -> Diag {
    Diag::new(&codes::UNSUPPORTED_SYNTAX, "mimic fmt: formatting would change this file's meaning; it was left as it is (please report this)", crate::Span::default())
}

/// How many primitives and operators `text` writes as glyphs and how many
/// as words (`print` reads the same either way and is not counted): the
/// form a file, or a project, mostly uses.
pub fn forms(text: &str) -> (usize, usize) {
    let (mut glyphs, mut words) = (text.matches('▷').count(), text.matches("|>").count());
    for p in PRIMS.iter().filter(|p| p.word != "print") {
        glyphs += text.matches(p.glyph).count();
        words += text.split(|c: char| !c.is_alphanumeric() && c != '_').filter(|t| *t == p.word).count();
    }
    (glyphs, words)
}

/// A piece of code (a signature, the code between backticks in a comment)
/// in words or glyphs: its primitives, operators and `module`/`fn`. It
/// comes back as it is when it does not lex, or would not lex to the same.
pub fn respell_code(code: &str, glyphs: bool) -> String {
    let Ok(toks) = lex(code) else { return code.to_string() };
    let edits: Vec<Edit> = toks.iter().filter(|t| t.tok != Tok::Eof).filter_map(|t| Some((t.span.start, t.span.end, respell(t, glyphs, false)?.to_string(), t.tok.clone()))).collect();
    let out = apply(code, &edits, glyphs);
    match lex(&out) {
        Ok(back) if same(&toks, &back) => out,
        _ => code.to_string(),
    }
}

/// A change to the text: the bytes `start..end` written as `new` (the
/// token's kind, for the spacing between words).
type Edit<'a> = (usize, usize, String, Tok<'a>);

/// `src` with `edits` (in order, not overlapping), words kept apart from
/// their neighbours.
fn apply(src: &str, edits: &[Edit<'_>], glyphs: bool) -> String {
    let mut out = String::with_capacity(src.len());
    let mut at = 0;
    for (start, end, new, tok) in edits {
        out.push_str(&src[at..*start]);
        // a word must not run into a neighbouring word: `xs¨f` → `xs each f`;
        // nor the words of `∘.` and `∙` into their functions (`a +∙× b` →
        // `a + inner_product * b`)
        let apart = !glyphs && matches!(tok, Tok::Prim(crate::glyphs::Prim::Outer | crate::glyphs::Prim::Inner));
        if new.starts_with(wordy) && out.chars().last().is_some_and(|c| wordy(c) || (apart && !c.is_whitespace())) {
            out.push(' ');
        }
        out.push_str(new);
        if new.ends_with(wordy) && !new.is_empty() && src[*end..].chars().next().is_some_and(|c| wordy(c) || (apart && !c.is_whitespace())) {
            out.push(' ');
        }
        at = *end;
    }
    out.push_str(&src[at..]);
    out
}

/// The same program: the same tokens, whatever their spelling (`let x =`
/// and `x ←` are one binding, `=` and `↩` one reassignment).
fn same(a: &[Token<'_>], b: &[Token<'_>]) -> bool {
    fn canon<'a>(ts: &[Token<'a>]) -> Vec<Tok<'a>> {
        let mut out: Vec<Tok<'a>> = Vec::with_capacity(ts.len());
        let mut i = 0;
        while i < ts.len() {
            let t = &ts[i].tok;
            // `let [mut] name =` / `let [mut] name ←` → `[mut] name ←`
            if *t == Tok::Let {
                let m = usize::from(ts.get(i + 1).is_some_and(|t| t.tok == Tok::Mut));
                if ts.get(i + 1 + m).is_some_and(|t| matches!(t.tok, Tok::Ident(_))) && ts.get(i + 2 + m).is_some_and(|t| matches!(t.tok, Tok::Assign | Tok::Bind)) {
                    out.extend(ts[i + 1..i + 2 + m].iter().map(|t| t.tok.clone()));
                    out.push(Tok::Bind);
                    i += 3 + m;
                    continue;
                }
            }
            // `mut name =` → `mut name ←`
            if *t == Tok::Mut && ts.get(i + 1).is_some_and(|t| matches!(t.tok, Tok::Ident(_))) && ts.get(i + 2).is_some_and(|t| t.tok == Tok::Assign) {
                out.extend([Tok::Mut, ts[i + 1].tok.clone(), Tok::Bind]);
                i += 3;
                continue;
            }
            out.push(if *t == Tok::Reassign { Tok::Assign } else { t.clone() });
            i += 1;
        }
        out
    }
    canon(a) == canon(b)
}

/// The respellings of a program's statements: in glyphs `let x = v` is
/// `x ← v` (`let mut x = v`, `mut x ← v`) and a reassignment's `=` is `↩`;
/// in words the other way. A `let` with a type, a tuple or an `else` keeps
/// its `let`; the `=` of a `let`, a `const`, a `type`, a default value or
/// `if let` stays `=`.
fn statements<'a>(toks: &[Token<'a>], glyphs: bool, edits: &mut Vec<Edit<'a>>) {
    // per open bracket: whether it is a block (statements inside), and the
    // statement now read in it: its first token
    struct Frame {
        block: bool,
        first: Option<usize>,
    }
    let mut frames = vec![Frame { block: false, first: None }];
    let toks: Vec<&Token<'a>> = toks.iter().filter(|t| t.tok != Tok::Eof).collect();
    // the end of the statement starting at `i` in its frame: whether an
    // `else` is in it (`let x = f() else { … }` keeps its `let`)
    let has_else = |i: usize| {
        let mut depth = 0usize;
        for t in &toks[i..] {
            match t.tok {
                Tok::LBrace | Tok::LParen | Tok::LBracket => depth += 1,
                Tok::RBrace | Tok::RParen | Tok::RBracket if depth == 0 => return false,
                Tok::RBrace | Tok::RParen | Tok::RBracket => depth -= 1,
                Tok::Newline | Tok::Semi if depth == 0 => return false,
                Tok::Else if depth == 0 => return true,
                _ => {}
            }
        }
        false
    };
    for i in 0..toks.len() {
        let t = toks[i];
        let f = frames.last_mut().expect("the file's frame");
        match t.tok {
            Tok::Newline | Tok::Semi => {
                f.first = None;
                continue;
            }
            Tok::RBrace | Tok::RParen | Tok::RBracket => {
                if frames.len() > 1 {
                    frames.pop();
                }
                continue;
            }
            _ => {}
        }
        let first = *f.first.get_or_insert(i);
        let block = f.block;
        if matches!(t.tok, Tok::LBrace | Tok::LParen | Tok::LBracket) {
            frames.push(Frame { block: t.tok == Tok::LBrace, first: None });
            continue;
        }
        let at = |k: usize| toks.get(k).map(|t| &t.tok);
        // `const x ← 1`, `let x: T ← v`: `=` in words, wherever it is
        if !block {
            if t.tok == Tok::Bind && !glyphs {
                edits.push((t.span.start, t.span.end, "=".into(), Tok::Assign));
            }
            continue;
        }
        let starts = toks[first].tok.clone();
        // `mut x = v` (a binding, as `mut x ← v`)
        let bare_mut = starts == Tok::Mut && i == first + 2 && matches!(at(first + 1), Some(Tok::Ident(_)));
        match t.tok {
            // `let [mut] x =` → `[mut] x ←`
            Tok::Let if glyphs && i == first => {
                let m = usize::from(at(i + 1) == Some(&Tok::Mut));
                if matches!(at(i + 1 + m), Some(Tok::Ident(_))) && matches!(at(i + 2 + m), Some(Tok::Assign | Tok::Bind)) && !has_else(i) {
                    // (the `let` and the spaces after it)
                    edits.push((t.span.start, toks[i + 1].span.start, String::new(), Tok::Let));
                    let a = toks[i + 2 + m];
                    if a.text != "←" {
                        edits.push((a.span.start, a.span.end, "←".into(), Tok::Bind));
                    }
                }
            }
            // `[mut] x ←` → `let [mut] x =`
            Tok::Bind if !glyphs => {
                let bare = i >= 1 && matches!(at(i - 1), Some(Tok::Ident(_))) && (i - 1 == first || (i >= 2 && i - 2 == first && at(first) == Some(&Tok::Mut)));
                if bare {
                    let s = toks[first].span.start;
                    edits.push((s, s, "let ".into(), Tok::Let));
                }
                edits.push((t.span.start, t.span.end, "=".into(), Tok::Assign));
            }
            Tok::Assign if bare_mut => {
                if glyphs {
                    edits.push((t.span.start, t.span.end, "←".into(), Tok::Bind));
                } else {
                    let s = toks[first].span.start;
                    edits.push((s, s, "let ".into(), Tok::Let));
                }
            }
            // a reassignment's `=` → `↩`
            Tok::Assign if glyphs => {
                let declares = matches!(starts, Tok::Let | Tok::Mut | Tok::Type | Tok::Pub) || matches!(&starts, Tok::Ident("const"));
                let lets = toks[first..i].iter().any(|t| t.tok == Tok::Let);
                if !declares && !lets {
                    edits.push((t.span.start, t.span.end, "↩".into(), Tok::Reassign));
                }
            }
            _ => {}
        }
    }
}

/// The comments in `gap` (text between two tokens, starting at byte `base`
/// of the file) respelled: `//` ↔ `⍝`, and the code between backticks in
/// words or glyphs.
fn comments(gap: &str, base: usize, glyphs: bool, edits: &mut Vec<Edit<'_>>) {
    let mut k = 0;
    while k < gap.len() {
        let rest = &gap[k..];
        let mark = if rest.starts_with("//") {
            2
        } else if rest.starts_with('⍝') {
            '⍝'.len_utf8()
        } else {
            k += rest.chars().next().map_or(1, char::len_utf8);
            continue;
        };
        let end = rest.find('\n').unwrap_or(rest.len());
        let want = if glyphs { "⍝" } else { "//" };
        if &rest[..mark] != want {
            edits.push((base + k, base + k + mark, want.into(), Tok::Newline));
        }
        // `code` in the comment
        let text = &rest[mark..end];
        let mut ticks = text.match_indices('`').map(|(p, _)| p);
        while let (Some(a), Some(b)) = (ticks.next(), ticks.next()) {
            let code = &text[a + 1..b];
            let new = respell_code(code, glyphs);
            if new != code {
                let s = base + k + mark + a + 1;
                edits.push((s, s + code.len(), new, Tok::Newline));
            }
        }
        k += end;
    }
}

pub fn format(src: &str, glyphs: bool) -> Result<String, Diag> {
    format_as(src, glyphs, true)
}

/// [`format`]; `code`: a program (not a project's configuration), whose
/// statements are respelled too.
fn format_as(src: &str, glyphs: bool, code: bool) -> Result<String, Diag> {
    let out = format_bits(src, glyphs, code, false)?;
    // `⟪…⟫` written `<<…>>` must still lex to the same tokens
    if !glyphs && src.contains('⟪') {
        let (a, b) = (lex(&out)?, lex(src)?);
        if !a.iter().map(|t| &t.tok).eq(b.iter().map(|t| &t.tok)) {
            return format_bits(src, glyphs, code, true);
        }
    }
    Ok(out)
}

fn format_bits(src: &str, glyphs: bool, code: bool, keep_bits: bool) -> Result<String, Diag> {
    let toks = lex(src)?;
    // 1. spellings: tokens, statements, comments
    let mut edits: Vec<Edit> = Vec::new();
    let mut at = 0;
    for t in &toks {
        comments(&src[at..t.span.start], at, glyphs, &mut edits);
        at = t.span.end;
        if t.tok == Tok::Eof {
            break;
        }
        if let Some(new) = respell(t, glyphs, keep_bits) {
            // (a reassignment's `=` is decided by `statements`)
            edits.push((t.span.start, t.span.end, new.to_string(), t.tok.clone()));
        }
    }
    if at < src.len() {
        comments(&src[at..], at, glyphs, &mut edits);
    }
    if code {
        statements(&toks, glyphs, &mut edits);
    }
    // (in order; an insertion before the token at the same place)
    edits.sort_by_key(|e| (e.0, e.1 != e.0));
    edits.dedup_by(|b, a| a.0 == b.0 && a.1 == b.1);
    let out = apply(src, &edits, glyphs);
    // 2. indentation, from the tokens of the respelled text
    let toks2 = lex(&out)?;
    let mut depth_at_line: Vec<Option<(usize, bool)>> = Vec::new(); // per line: depth before it, starts with a closer
    let mut depth: usize = 0;
    let mut line_of_first: Option<u32> = None;
    let mut inside_string_lines: Vec<u32> = Vec::new();
    let mut end_depth: Vec<Option<usize>> = Vec::new();
    for t in &toks2 {
        let line = t.span.line as usize;
        if matches!(t.tok, Tok::Newline | Tok::Eof) {
            continue;
        }
        if depth_at_line.len() <= line {
            depth_at_line.resize(line + 1, None);
        }
        if line_of_first != Some(t.span.line) {
            line_of_first = Some(t.span.line);
            if depth_at_line[line].is_none() {
                let closer = matches!(t.tok, Tok::RBrace | Tok::RParen | Tok::RBracket | Tok::BitsClose);
                depth_at_line[line] = Some((depth, closer));
            }
        }
        // a token over several lines (a string): its other lines stay as they are
        let text = &out[t.span.start..t.span.end];
        for k in 1..=text.matches('\n').count() as u32 {
            inside_string_lines.push(t.span.line + k);
        }
        match t.tok {
            Tok::LBrace | Tok::LParen | Tok::LBracket | Tok::BitsOpen => depth += 1,
            Tok::RBrace | Tok::RParen | Tok::RBracket | Tok::BitsClose => depth = depth.saturating_sub(1),
            _ => {}
        }
        // the depth after this line's tokens (a comment below sits there)
        let last = t.span.line as usize + text.matches('\n').count();
        if end_depth.len() <= last {
            end_depth.resize(last + 1, None);
        }
        end_depth[last] = Some(depth);
    }
    let mut lines = Vec::new();
    let mut blank = 0;
    for (i, line) in out.split('\n').enumerate() {
        let n = i as u32 + 1;
        if inside_string_lines.contains(&n) {
            lines.push(line.to_string());
            blank = 0;
            continue;
        }
        let body = line.trim();
        if body.is_empty() {
            blank += 1;
            // no blank line right after an opening bracket
            let after_open = lines.last().is_some_and(|l: &String| l.ends_with(['{', '(', '[']));
            if blank <= 1 && !lines.is_empty() && !after_open {
                lines.push(String::new());
            }
            continue;
        }
        // nor right before a closing one
        if body.starts_with(['}', ')', ']']) && lines.last().is_some_and(|l| l.is_empty()) {
            lines.pop();
        }
        blank = 0;
        let d = match depth_at_line.get(n as usize).copied().flatten() {
            Some((d, closer)) => d.saturating_sub(closer as usize),
            // a line of only a comment: as deep as where it sits
            None => end_depth.iter().take(n as usize).rev().flatten().next().copied().unwrap_or(0),
        };
        // a contract line (`requires …`, `ensures …`) under a function's
        // signature: one level in, like the body it describes
        let contract = |l: &str| l.starts_with("requires ") || l.starts_with("ensures ");
        let d = if contract(body)
            && lines.last().is_some_and(|l: &String| {
                let l = l.trim_start();
                l.starts_with("fn ") || l.starts_with("pub fn ") || l.starts_with("ƒ") || l.starts_with("pub ƒ") || l.starts_with("⇑ ƒ") || contract(l)
            }) {
            d + 1
        } else {
            d
        };
        lines.push(format!("{}{}", "    ".repeat(d), body.trim_end()));
    }
    while lines.last().is_some_and(|l| l.is_empty()) {
        lines.pop();
    }
    let mut text = lines.join("\n");
    text.push('\n');
    // 3. the same program: the same tokens, whatever their spelling
    let check = lex(&text)?;
    if !same(&toks, &check) {
        return Err(changed_meaning());
    }
    Ok(text)
}

#[cfg(test)]
mod tests {
    use super::{format, format_file};

    #[test]
    fn words_and_glyphs() {
        let src = "module main\n\nfn main() {\nprint(⍳ 4 ¨ (x ⇒ x × x) ▷ +/)   \n\n\n  let ok = 1 ≠ 2 ∧ ¬ false\n}\n";
        let w = format(src, false).unwrap();
        assert_eq!(w, "module main\n\nfn main() {\n    print(iota 4 each (x => x * x) |> sum)\n\n    let ok = 1 != 2 and not false\n}\n");
        let g = format(&w, true).unwrap();
        assert_eq!(g, "§ main\n\nƒ main() {\n    ⎕(⍳ 4 ¨ (x ⇒ x × x) ▷ +/)\n\n    ok ← 1 ≠ 2 ∧ ¬ false\n}\n");
        assert_eq!(format(&g, false).unwrap(), w);
    }

    #[test]
    fn and_or_reductions_keep_their_slash() {
        // `∧/` is one token (all): `--glyphs` must not respell its `/` as `÷`
        let src = "module main\nfn main() {\n    let ys = [true false] |> ∧/\n    let zs = ∨/ [true]\n}\n";
        let g = format(src, true).unwrap();
        assert!(g.contains("▷ ∧/") && g.contains("∨/ [true]"), "{g}");
    }

    #[test]
    fn a_file_that_does_not_parse_is_left_alone() {
        let src = "module main\nfn main() {\n    let x = 4 / 2 (\n}\n";
        assert!(format_file("main.mim", src, true).is_err());
        let ok = "module main\nfn main() {\n    let x = 4 / 2\n}\n";
        assert!(format_file("main.mim", ok, true).unwrap().contains("4 ÷ 2"));
    }

    #[test]
    fn array_core_glyphs_round_trip() {
        let g = "§ main\nƒ f(a, b, xs, m) { (a +∙× b, xs ∘.× xs, ⍋ xs, xs ∊ b, m ⌹, √ a, xs » 1, xs « 2, xs ⊖ 1, [2 2] ⊤ 3, 2 ⊥ xs, xs ⊇ ⍸ xs, a ⌸ b, xs ⍷ b, xs ↕ 2, m ⍤ 1, m ⌺ (3, f), xs ⊐ b, ⍒ xs) }\n";
        let w = format(g, false).unwrap();
        assert!(w.contains("a + inner_product * b") && w.contains("xs outer_product * xs") && w.contains("grade_up xs") && w.contains("xs in b"), "{w}");
        assert_eq!(format(&w, true).unwrap().replace("+ ∙ ×", "+∙×").replace("∘. ×", "∘.×"), g);
        let d = "module main\nfn f(xs) { \\+ xs \\j \\@ xs }\n";
        assert_eq!(format(d, true).unwrap(), "§ main\nƒ f(xs) { ⍋ xs ⊇ ⍸ xs }\n");
    }

    #[test]
    fn words_do_not_run_together() {
        assert_eq!(format("module main\nfn f(xs) { xs¨g }\n", false).unwrap(), "module main\nfn f(xs) { xs each g }\n");
    }

    #[test]
    fn comments_and_strings_stay() {
        let src = "§ main\n// a comment ¨\nfn main() {\n        // inside\n  print('raw ¨ {x}')\n\n  // last\n}\n";
        assert_eq!(format(src, false).unwrap(), "module main\n// a comment ¨\nfn main() {\n    // inside\n    print('raw ¨ {x}')\n\n    // last\n}\n");
    }

    #[test]
    fn syntax_glyphs_both_ways() {
        // `§ ƒ ← ↩ ⍝` and their words: `module`, `fn`, `let … =`, a
        // reassignment's `=`, `//`
        let w = "module main\n\n// the `sum` of `x * 2`\nfn f(xs: [i64]) -> i64 {\n    let a = 1\n    let mut b = 2\n    let c: i64 = 3\n    let (d, e) = (4, 5)\n    let g = xs[0] else { return 0 }\n    b = b + a\n    b += c\n    if let Some(h) = find(xs, 2) { b = h }\n    b + d + e + g\n}\n\nfn k(x: i64, y: i64 = 2) -> i64 { x * y }\n";
        let g = format_file("main.mim", w, true).unwrap();
        assert_eq!(
            g,
            "§ main\n\n⍝ the `+/` of `x × 2`\nƒ f(xs: [i64]) → i64 {\n    a ← 1\n    mut b ← 2\n    let c: i64 = 3\n    let (d, e) = (4, 5)\n    let g = xs[0] else { return 0 }\n    b ↩ b + a\n    b +↩ c\n    if let Some(h) = find(xs, 2) { b ↩ h }\n    b + d + e + g\n}\n\nƒ k(x: i64, y: i64 = 2) → i64 { x × y }\n"
        );
        assert_eq!(format_file("main.mim", &g, false).unwrap(), w);
        // a file of both forms is not formatted either way (`--check` fails)
        let mixed = "§ main\n\nfn main() {\n    x ← 1\n    // one\n    print(x)\n}\n";
        assert_ne!(format_file("main.mim", mixed, true).unwrap(), mixed);
        assert_ne!(format_file("main.mim", mixed, false).unwrap(), mixed);
        assert_eq!(format_file("main.mim", mixed, false).unwrap(), "module main\n\nfn main() {\n    let x = 1\n    // one\n    print(x)\n}\n");
        // `mut x ↩ 1`, `\=`, a digraph: the same
        assert_eq!(format("module main\nfn f() {\n    mut x = 1\n    x \\= 2\n}\n", false).unwrap(), "module main\nfn f() {\n    let mut x = 1\n    x = 2\n}\n");
    }

    #[test]
    fn code_in_comments() {
        let g = format("§ main\n⍝ `⍳ n ¨ f` and `≢ xs`, not `a b c\nƒ f() { 1 }\n", false).unwrap();
        assert_eq!(g, "module main\n// `iota n each f` and `len xs`, not `a b c\nfn f() { 1 }\n");
        // what does not lex stays as written
        assert_eq!(format("module main\n// `\"open` and `x |> f`\n", true).unwrap(), "§ main\n⍝ `\"open` and `x ▷ f`\n");
    }
}

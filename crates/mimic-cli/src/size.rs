//! `mimic build --size`: what an executable's bytes are, section by section
//! (ELF, Mach-O and PE alike), grouped as code, read-only data, data,
//! unwinding tables and memory zero-filled at start (not in the file).

use object::{Object, ObjectSection, SectionKind};
use std::path::Path;

/// The sizes of an executable's parts, in bytes.
#[derive(Default, Debug, Clone, PartialEq)]
pub struct Sizes {
    /// The whole file.
    pub file: u64,
    /// Machine code (`.text`, `__text`, `__stubs`…).
    pub code: u64,
    /// Constants and strings.
    pub rodata: u64,
    /// Variables with a starting value (thread-local ones too).
    pub data: u64,
    /// Unwinding tables (`.eh_frame`, `__unwind_info`, `.pdata`…).
    pub unwind: u64,
    /// Memory zeroed at start (`.bss`): not in the file.
    pub zero: u64,
    /// Each section: its name, its group and its size.
    pub sections: Vec<(String, &'static str, u64)>,
}

fn group(name: &str, kind: SectionKind) -> &'static str {
    let n = name.trim_start_matches(['.', '_']);
    if n.contains("eh_frame") || n.contains("unwind") || n == "pdata" || n == "xdata" || n.contains("gcc_except") {
        return "unwind";
    }
    match kind {
        SectionKind::Text => "code",
        SectionKind::ReadOnlyData | SectionKind::ReadOnlyDataWithRel | SectionKind::ReadOnlyString => "rodata",
        SectionKind::Data | SectionKind::Tls => "data",
        SectionKind::UninitializedData | SectionKind::UninitializedTls | SectionKind::Common => "zero",
        _ => "other",
    }
}

/// The sizes of the executable at `path`.
pub fn measure(path: &Path) -> Result<Sizes, String> {
    let bytes = std::fs::read(path).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    let file = object::File::parse(&*bytes).map_err(|e| format!("cannot read {} as an executable: {e}", path.display()))?;
    let mut s = Sizes { file: bytes.len() as u64, ..Sizes::default() };
    for sec in file.sections() {
        let name = sec.name().unwrap_or("?").to_string();
        let size = sec.size();
        if size == 0 {
            continue;
        }
        let g = group(&name, sec.kind());
        match g {
            "code" => s.code += size,
            "rodata" => s.rodata += size,
            "data" => s.data += size,
            "unwind" => s.unwind += size,
            "zero" => s.zero += size,
            _ => {}
        }
        s.sections.push((name, g, size));
    }
    Ok(s)
}

fn kb(n: u64) -> String {
    format!("{:.1} KB", n as f64 / 1024.0)
}

/// The report `mimic build --size` prints (standard error).
pub fn report(s: &Sizes) -> String {
    let names = |g: &str| {
        let v: Vec<&str> = s.sections.iter().filter(|(_, k, _)| *k == g).map(|(n, _, _)| n.as_str()).collect();
        if v.is_empty() { String::new() } else { format!("  ({})", v.join(", ")) }
    };
    let rest = s.file.saturating_sub(s.code + s.rodata + s.data + s.unwind);
    let mut out = format!("{:>12} {} in the file\n", "Size", kb(s.file));
    for (label, n, g) in [("code", s.code, "code"), ("read-only", s.rodata, "rodata"), ("data", s.data, "data"), ("unwinding", s.unwind, "unwind")] {
        if n > 0 {
            out += &format!("{:>12} {label:<10} {:>9}{}\n", "", kb(n), names(g));
        }
    }
    out += &format!("{:>12} {:<10} {:>9}  (headers, symbols, padding)\n", "", "other", kb(rest));
    if s.zero > 0 {
        out += &format!("{:>12} {:<10} {:>9}  (zeroed memory at start, not in the file)\n", "", "zeroed", kb(s.zero));
    }
    out
}

/// The sizes as JSON (`--emit-json`).
pub fn json(s: &Sizes) -> serde_json::Value {
    serde_json::json!({
        "file": s.file,
        "code": s.code,
        "rodata": s.rodata,
        "data": s.data,
        "unwind": s.unwind,
        "zeroed": s.zero,
        "sections": s.sections.iter().map(|(n, g, b)| serde_json::json!({ "name": n, "group": g, "bytes": b })).collect::<Vec<_>>(),
    })
}

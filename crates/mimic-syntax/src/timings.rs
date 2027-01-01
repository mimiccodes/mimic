//! `--timings`: where a command's time went, phase by phase, and which
//! caches it used. Off unless [`enable`] is called: a phase's mark then
//! costs a clock read, and nothing when it is off.
//!
//! Each mark is one entry, in the order they come, and the time since the
//! mark before at its own level: the driver's phases are level 0, code
//! generation's steps (inside the driver's "code generation") level 1.
//!
//! Under valgrind's callgrind on x86-64 Linux, each mark also asks it to
//! write its counts so far (a client request: on a machine without
//! valgrind, a few instructions that change nothing), so one run gives the
//! instructions of each phase: CI's compile-time check
//! (tools/compile-time.py) compares them between two compilers.

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

static ON: AtomicBool = AtomicBool::new(false);
static START: Mutex<Option<Instant>> = Mutex::new(None);
static LOG: Mutex<Vec<Entry>> = Mutex::new(Vec::new());
static NOTES: Mutex<Vec<(&'static str, String)>> = Mutex::new(Vec::new());

/// One phase: its name, its level (0: the driver's; 1: inside the level-0
/// phase that follows it), and its time in milliseconds.
#[derive(Clone, Debug)]
pub struct Entry {
    pub phase: &'static str,
    pub level: u8,
    pub ms: f64,
}

/// Start recording, from now.
pub fn enable() {
    *START.lock().unwrap_or_else(|e| e.into_inner()) = Some(Instant::now());
    ON.store(true, Ordering::Relaxed);
}

/// Whether phases are recorded.
pub fn on() -> bool {
    ON.load(Ordering::Relaxed)
}

/// A phase ended: it took `ms`.
pub fn record(phase: &'static str, level: u8, ms: f64) {
    if !on() {
        return;
    }
    LOG.lock().unwrap_or_else(|e| e.into_inner()).push(Entry { phase, level, ms });
    valgrind_dump(phase);
}

/// What a cache did (`runtime` → `prebuilt`), the last word kept.
pub fn note(what: &'static str, value: impl Into<String>) {
    if !on() {
        return;
    }
    let mut n = NOTES.lock().unwrap_or_else(|e| e.into_inner());
    let value = value.into();
    match n.iter_mut().find(|(k, _)| *k == what) {
        Some(e) => e.1 = value,
        None => n.push((what, value)),
    }
}

/// Everything recorded so far, the notes, and the time since [`enable`].
pub fn take() -> (Vec<Entry>, Vec<(&'static str, String)>, f64) {
    let total = START.lock().unwrap_or_else(|e| e.into_inner()).map_or(0.0, |s| s.elapsed().as_secs_f64() * 1e3);
    let log = std::mem::take(&mut *LOG.lock().unwrap_or_else(|e| e.into_inner()));
    let notes = std::mem::take(&mut *NOTES.lock().unwrap_or_else(|e| e.into_inner()));
    (log, notes, total)
}

/// The table `--timings` prints: each phase with its time and share of the
/// whole, the steps of code generation indented under it, then the caches.
pub fn table(log: &[Entry], notes: &[(&'static str, String)], total: f64) -> String {
    let mut out = String::from("Timings (ms)\n");
    let share = |ms: f64| if total > 0.0 { ms / total * 100.0 } else { 0.0 };
    let mut pending: Vec<&Entry> = Vec::new();
    for e in log {
        if e.level > 0 {
            pending.push(e);
            continue;
        }
        out += &format!("  {:<22} {:>9.1} {:>5.1}%\n", e.phase, e.ms, share(e.ms));
        for s in pending.drain(..) {
            out += &format!("    {:<20} {:>9.1} {:>5.1}%\n", s.phase, s.ms, share(s.ms));
        }
    }
    for s in pending {
        out += &format!("    {:<20} {:>9.1} {:>5.1}%\n", s.phase, s.ms, share(s.ms));
    }
    // (what no phase covers: reading arguments, the build's key, saying what was made)
    let rest = total - log.iter().filter(|e| e.level == 0).map(|e| e.ms).sum::<f64>();
    if rest > 0.0 {
        out += &format!("  {:<22} {:>9.1} {:>5.1}%\n", "other", rest, share(rest));
    }
    out += &format!("  {:<22} {:>9.1}\n", "total", total);
    if !notes.is_empty() {
        let n: Vec<String> = notes.iter().map(|(k, v)| format!("{k} {v}")).collect();
        out += &format!("  caches: {}\n", n.join(", "));
    }
    out
}

/// The same as one line of JSON (`--timings=json`).
pub fn json(log: &[Entry], notes: &[(&'static str, String)], total: f64) -> String {
    let esc = |s: &str| s.replace('\\', "\\\\").replace('"', "\\\"");
    let phases: Vec<String> = log.iter().map(|e| format!("{{\"phase\":\"{}\",\"level\":{},\"ms\":{:.3}}}", esc(e.phase), e.level, e.ms)).collect();
    let caches: Vec<String> = notes.iter().map(|(k, v)| format!("\"{}\":\"{}\"", esc(k), esc(v))).collect();
    format!("{{\"timings\":{{\"version\":1,\"phases\":[{}],\"caches\":{{{}}},\"total_ms\":{:.3}}}}}", phases.join(","), caches.join(","), total)
}

/// Callgrind's CALLGRIND_DUMP_STATS_AT(phase): its counts so far written
/// and set to zero (valgrind's client request: four rotations of rdi by
/// 128 bits in all and `xchg rbx, rbx`, which valgrind recognises and a
/// processor runs as nothing).
#[cfg(all(target_arch = "x86_64", target_os = "linux"))]
fn valgrind_dump(phase: &str) {
    const DUMP_STATS_AT: usize = ((b'C' as usize) << 24) | ((b'T' as usize) << 16) | 3;
    let name = std::ffi::CString::new(phase).unwrap_or_default();
    let args: [usize; 6] = [DUMP_STATS_AT, name.as_ptr() as usize, 0, 0, 0, 0];
    let mut result: usize = 0;
    // SAFETY: the sequence only rotates rdi back to its value and swaps rbx
    // with itself; valgrind, when present, reads `args` (alive here)
    unsafe {
        std::arch::asm!(
            "rol rdi, 3", "rol rdi, 13", "rol rdi, 61", "rol rdi, 51", "xchg rbx, rbx",
            inout("rdx") result,
            in("rax") args.as_ptr(),
            inout("rdi") 0usize => _,
            options(nostack),
        );
    }
    let _ = result;
}

#[cfg(not(all(target_arch = "x86_64", target_os = "linux")))]
fn valgrind_dump(_phase: &str) {}

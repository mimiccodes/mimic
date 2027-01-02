//! Work the compiler splits over its threads: one item (a function, a
//! module) per task, the results given back in the items' order, so what
//! the compiler says is the same whatever the number of threads.
//!
//! The number of threads is `MIMIC_THREADS` when it is set (`1`: all on the
//! calling thread), else the machine's.

use std::sync::Mutex;
use std::sync::OnceLock;

/// The compiler's threads for its own work.
pub fn threads() -> usize {
    if let Some(n) = ONLY.get() {
        return n;
    }
    static N: OnceLock<usize> = OnceLock::new();
    *N.get_or_init(|| {
        std::env::var("MIMIC_THREADS")
            .ok()
            .and_then(|v| v.trim().parse::<usize>().ok())
            .filter(|&n| n > 0)
            .unwrap_or_else(|| std::thread::available_parallelism().map(|n| n.get()).unwrap_or(1))
    })
}

/// Type inference, and the lexing and parse of a long file's top-level
/// blocks, split over the threads too (the same answers either way); off
/// with `MIMIC_PAR_INFER=0`.
pub fn parallel_infer() -> bool {
    if let Some(on) = SWITCH.get() {
        return on;
    }
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("MIMIC_PAR_INFER").is_none_or(|v| v != "0"))
}

/// `f()` with [`parallel_infer`] on or off (for tests).
pub fn with_parallel_infer<R>(on: bool, f: impl FnOnce() -> R) -> R {
    let before = SWITCH.replace(Some(on));
    let r = f();
    SWITCH.set(before);
    r
}

/// `f()` with the work it splits on `n` threads (for tests that compare
/// one with many).
pub fn with_threads<R>(n: usize, f: impl FnOnce() -> R) -> R {
    let before = ONLY.replace(Some(n.max(1)));
    let r = f();
    ONLY.set(before);
    r
}

thread_local! {
    /// The number [`with_threads`] set on this thread.
    static ONLY: std::cell::Cell<Option<usize>> = const { std::cell::Cell::new(None) };
    /// The switch [`with_parallel_infer`] set on this thread.
    static SWITCH: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
    /// This thread is one of [`run`]'s.
    static WORKER: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Whether this thread is running a task of [`map`] and the like (work
/// it splits runs on it, one item after another).
pub fn on_worker() -> bool {
    WORKER.get()
}

/// (deep expressions are walked recursively: as much stack as the main thread's)
const STACK: usize = 64 << 20;

/// Runs `f` on each chunk of work on up to [`threads`] threads, the
/// results in the chunks' order.
fn run<C: Send, R: Send>(chunks: Vec<C>, f: impl Fn(C) -> R + Sync) -> Vec<R> {
    let n = threads().min(chunks.len());
    // (work split again inside a task runs on that task's thread)
    if n <= 1 || WORKER.get() {
        return chunks.into_iter().map(f).collect();
    }
    let total = chunks.len();
    let queue = Mutex::new(chunks.into_iter().enumerate());
    let done: Mutex<Vec<(usize, R)>> = Mutex::new(Vec::with_capacity(total));
    std::thread::scope(|s| {
        let workers: Vec<_> = (0..n)
            .map(|_| {
                // (joined below, by join_all)
                std::thread::Builder::new()
                    .stack_size(STACK)
                    .spawn_scoped(s, || {
                        WORKER.set(true);
                        loop {
                            let Some((i, c)) = queue.lock().unwrap().next() else { break };
                            let r = f(c);
                            done.lock().unwrap().push((i, r));
                        }
                    })
                    .expect("a thread for the compiler's work")
            })
            .collect();
        join_all(workers);
    });
    let mut done = done.into_inner().unwrap();
    done.sort_unstable_by_key(|(i, _)| *i);
    done.into_iter().map(|(_, r)| r).collect()
}

/// Wait for each of these threads to end (a thread's panic goes on in the
/// caller). A thread's handle is never just dropped: that detaches it
/// (`pthread_detach`), and detaching a thread that was ending at that very
/// moment crashed the compiler on Linux (SIGSEGV inside `pthread_detach`,
/// without a word: a worker that finds no work left ends at once, while
/// the next is still being started). Joined, a thread is freed once, by
/// the joiner, after it has ended.
pub fn join_all<T>(threads: Vec<std::thread::ScopedJoinHandle<'_, T>>) {
    for t in threads {
        if let Err(e) = t.join() {
            std::panic::resume_unwind(e);
        }
    }
}

/// A thread left to run on its own, which a plain `drop` of its handle
/// would detach (see [`join_all`]): the handle is kept, and joined once
/// the thread has finished (those that have are joined at each call).
pub fn let_run(thread: std::thread::JoinHandle<()>) {
    static RUNNING: Mutex<Vec<std::thread::JoinHandle<()>>> = Mutex::new(Vec::new());
    let mut running = RUNNING.lock().unwrap_or_else(|e| e.into_inner());
    let (done, mut live): (Vec<_>, Vec<_>) = std::mem::take(&mut *running).into_iter().partition(|t| t.is_finished());
    live.push(thread);
    *running = live;
    drop(running);
    for t in done {
        let _ = t.join();
    }
}

/// Free `value` on another thread, the caller going on at once (the
/// compiler's trees took a tenth of a small build to free). One thread
/// does all of it, for the life of the process: started once, waiting for
/// work when its handle is let go, and never ending, so no thread is
/// detached while it ends (see [`join_all`]).
pub fn free_later<T: Send + 'static>(value: T) {
    use std::sync::mpsc::{Sender, channel};
    type Job = Box<dyn Send>;
    static FREER: OnceLock<Option<Mutex<Sender<Job>>>> = OnceLock::new();
    let freer = FREER.get_or_init(|| {
        let (tx, rx) = channel::<Job>();
        let started = std::thread::Builder::new().name("mimic-free".into()).stack_size(STACK).spawn(move || {
            for job in rx {
                drop(job);
            }
        });
        started.ok().map(|_| Mutex::new(tx))
    });
    let value: Job = Box::new(value);
    // (no thread could be had: freed here)
    let rest = match freer {
        Some(tx) => tx.lock().unwrap_or_else(|e| e.into_inner()).send(value).err().map(|e| e.0),
        None => Some(value),
    };
    drop(rest);
}

/// About four chunks per thread, so a slow one does not hold the others up.
fn chunk_len(len: usize) -> usize {
    len.div_ceil(threads() * 4).max(1)
}

/// `f(i, item)` for every item, on all threads; the results in order.
pub fn map<T: Sync, R: Send>(items: &[T], f: impl Fn(usize, &T) -> R + Sync) -> Vec<R> {
    if threads() == 1 || items.len() < 2 || WORKER.get() {
        return items.iter().enumerate().map(|(i, x)| f(i, x)).collect();
    }
    let c = chunk_len(items.len());
    let chunks: Vec<(usize, &[T])> = items.chunks(c).enumerate().map(|(k, ch)| (k * c, ch)).collect();
    run(chunks, |(at, ch)| ch.iter().enumerate().map(|(i, x)| f(at + i, x)).collect::<Vec<R>>()).into_iter().flatten().collect()
}

/// [`map`] with a state for each run of items a thread takes on: `init()`
/// made before the run, `f(state, i, item)` for each item of it.
pub fn map_init<T: Sync, S, R: Send>(items: &[T], init: impl Fn() -> S + Sync, f: impl Fn(&mut S, usize, &T) -> R + Sync) -> Vec<R> {
    if threads() == 1 || items.len() < 2 || WORKER.get() {
        let mut st = init();
        return items.iter().enumerate().map(|(i, x)| f(&mut st, i, x)).collect();
    }
    let c = chunk_len(items.len());
    let chunks: Vec<(usize, &[T])> = items.chunks(c).enumerate().map(|(k, ch)| (k * c, ch)).collect();
    run(chunks, |(at, ch)| {
        let mut st = init();
        ch.iter().enumerate().map(|(i, x)| f(&mut st, at + i, x)).collect::<Vec<R>>()
    })
    .into_iter()
    .flatten()
    .collect()
}

/// `f(i, item)` for every item, each changed in place, on all threads; the
/// results in order.
pub fn map_mut<T: Send, R: Send>(items: &mut [T], f: impl Fn(usize, &mut T) -> R + Sync) -> Vec<R> {
    if threads() == 1 || items.len() < 2 || WORKER.get() {
        return items.iter_mut().enumerate().map(|(i, x)| f(i, x)).collect();
    }
    let c = chunk_len(items.len());
    let chunks: Vec<(usize, &mut [T])> = items.chunks_mut(c).enumerate().map(|(k, ch)| (k * c, ch)).collect();
    run(chunks, |(at, ch)| ch.iter_mut().enumerate().map(|(i, x)| f(at + i, x)).collect::<Vec<R>>()).into_iter().flatten().collect()
}

#[cfg(test)]
mod tests {
    // Threads that end at once (no work left for them) while the next ones
    // are started, thousands of times: their handles dropped as they ended
    // crashed the compiler inside pthread_detach on Linux (SIGSEGV, about
    // one `mimic check` in a few thousand with more threads than cores).
    #[test]
    fn threads_ending_at_once_are_joined() {
        let xs: Vec<u64> = (0..64).collect();
        for _ in 0..400 {
            let r = super::with_threads(64, || super::map(&xs, |_, x| x + 1));
            assert_eq!(r.len(), 64);
        }
        for k in 0..200u64 {
            super::free_later(vec![k; 16]);
        }
    }

    #[test]
    fn results_in_order() {
        let xs: Vec<u64> = (0..10_000).collect();
        assert_eq!(super::map(&xs, |i, x| (i as u64) * 1000 + x * 2), xs.iter().map(|x| x * 1000 + x * 2).collect::<Vec<_>>());
        let mut ys = xs.clone();
        let r = super::map_mut(&mut ys, |i, y| {
            *y += 1;
            i
        });
        assert_eq!(r, (0..10_000).collect::<Vec<usize>>());
        assert_eq!(ys, (1..10_001).collect::<Vec<u64>>());
    }
}

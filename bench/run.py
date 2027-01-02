#!/usr/bin/env python3
"""Mimic's benchmark suite (see BENCHMARK.md).

Every folder here holds one benchmark in Mimic, C and Rust (main.mim,
main.c, main.rs) and the output they must all print (expected.txt).
A Rust version that needs crates is a cargo project in rust/ instead of
main.rs (built --offline: the crates must be in the local cargo cache).
A rayon/ cargo project is the parallel Rust version (with Rayon), timed on
all cores next to Mimic on all cores.

A folder with a load/ directory (load/main.rs, the load generator) is a
server benchmark: each
version is a server on port 18432, and the time is how long the load
generator takes to send its requests and check every response body
(expected.txt).
This builds each version the fastest way for its language, checks its output,
then times a warm-up run and 5 measured runs, on one core and on all cores,
and writes results.md with each time as a ratio to C.

    bench/run.py                 # everything
    bench/run.py fib sort        # some benchmarks
    bench/run.py --runs 3        # fewer timed runs
    bench/run.py --json out.json # also write the times as JSON
    bench/run.py --noise 8       # the gate's comparison with the same
                                 # compiler on both sides, 8 times: the
                                 # noise each benchmark's tolerance allows
                                 # (bench/noise/<platform>.json)
    bench/run.py --machine       # measure this machine's limits again
    bench/run.py --heldout       # the held-out set (bench/heldout/):
                                 # programs nobody tunes on, Mimic and C
                                 # only, into results-heldout.md, kept out
                                 # of the history; its versions timed in
                                 # turns, as the gate times (time_turns),
                                 # with each program's median and 95%
                                 # confidence interval over the rounds
    bench/run.py --heldout --system-cc   # also C built by the system's
                                 # compiler, against the baseline
    bench/run.py --heldout --runs 10 --span 5 --most-runs 60
                                 # a release measurement (aws-heldout.yml)
    bench/run.py --verify-opt    # every Mimic version built with
                                 # --verify-opt, its output checked on one
                                 # core and on all (CI; nothing timed)
    bench/run.py --gate OLD      # the speed gate: Mimic as built here
                                 # against the mimic at OLD (the code it
                                 # changes), on this machine, in turns
    bench/run.py --settle OLD fib vm   # a tie settled by wall time: the
                                 # named benchmarks built by both
                                 # compilers, timed in turns on one core
                                 # for many rounds, each one's median
                                 # new/old and its 95% confidence interval
                                 # (aws-settle.yml, on a machine of its
                                 # own), into bench/settle.md

The gate: each benchmark is built with both compilers and timed with
each in turn (old, new, old, new, …), on one core and on all, so both
meet the same machine and the same moment. A new time worse than the old
by more than the benchmark's tolerance is measured twice more and fails
if it is worse in 2 of the 3, and again later in the run. On Linux, where
`perf stat` counts, "worse" also needs the instructions or the cycles
over the tolerance (wall time alone is reported as "noise?" and does not
fail); on macOS and Windows, which have no perf, the retests are the check.
Where valgrind counts instead of perf (GitHub's Linux machines), every
benchmark's instructions on one core are counted on both sides too, and a
rise over COUNT_TOL (0.5%) fails by itself: the counts are deterministic,
so a 1% rise wall time cannot see on a shared machine still fails (the
self-check injects one, MIMIC_DEBUG_PAD, and must see it fail). The tolerance is twice the noise measured
for the benchmark on this platform (bench/noise/), at least 5% and at
most 25%. Comparing with numbers recorded on another run does not work on
shared machines: a CI job gets a different machine each time. --inject
builds the new side without LLVM's optimizer (MIMIC_DEBUG_DISABLE), a
real slowdown the gate must catch.

The machine's limits (peak floating-point rate and memory bandwidth, on
one core and on all, from bench/machine/) are measured once per machine
and kept in bench/target/. A benchmark whose work counts against one of
them says so in meta.json: {"bound": "compute", "flops": N} or
{"bound": "memory", "bytes": N}; its results then also show as a share
of what the machine can do.

Every run also appends its times to bench/history.jsonl (with the date, the
commit and the machine) and reports any Mimic time more than 10% slower
than the last run on the same machine.
"""

import argparse
import socket
import json
import math
import os
import platform
import shutil
import subprocess
import sys
import threading
import time
from pathlib import Path

HERE = Path(__file__).resolve().parent
ROOT = HERE.parent
OUT = HERE / "target"


WINDOWS = sys.platform == "win32"
EXE = ".exe" if WINDOWS else ""


def mimic_exe() -> str:
    if os.environ.get("MIMIC_EXE"):
        return os.environ["MIMIC_EXE"]
    built = ROOT / "target" / "release" / f"mimic{EXE}"
    return str(built) if built.exists() else "mimic"


def run(cmd, timeout=None, **kw):
    r = subprocess.run(cmd, capture_output=True, text=True, timeout=timeout, **kw)
    if r.returncode != 0:
        raise RuntimeError(f"{' '.join(map(str, cmd))} failed:\n{r.stdout}{r.stderr}")
    return r


def build(lang: str, src: Path, name: str) -> Path | None:
    """The executable for one version, or None when its compiler is missing."""
    exe = OUT / f"{name}-{lang}{EXE}"
    if lang == "mimic":
        r = run([mimic_exe(), "build", str(src), "--emit-json"])
        return Path(json.loads(r.stdout)["artifacts"][0]["path"])
    if lang in ("c", "c-system"):
        # this CPU's features: x86 names the CPU with -march, arm64 with -mcpu
        cpu = "-march=native" if platform.machine() in ("x86_64", "AMD64") else "-mcpu=native"
        libs = ["-lm"] if sys.platform.startswith("linux") else []  # glibc keeps maths apart
        cc = [mimic_exe(), "cc"] if lang == "c" else [system_cc()]
        run(cc + ["-O3", cpu, str(src), "-o", str(exe)] + libs)
    elif lang in ("rust", "rayon") and src.is_dir():
        # a cargo project (crates such as serde_json, from the local cache)
        if not shutil.which("cargo"):
            return None
        target = OUT / f"{name}-{lang}-cargo"
        # this CPU's features, as for the single-file Rust versions
        flags = (os.environ.get("RUSTFLAGS", "") + " -C target-cpu=native").strip()
        run(["cargo", "build", "--release", "--offline", "--quiet"], cwd=src, env={**os.environ, "CARGO_TARGET_DIR": str(target), "RUSTFLAGS": flags})
        meta = json.loads(run(["cargo", "metadata", "--no-deps", "--format-version", "1", "--offline"], cwd=src).stdout)
        return target / "release" / (meta["packages"][0]["targets"][0]["name"] + EXE)
    elif lang == "rust":
        if not shutil.which("rustc"):
            return None
        run(["rustc", "-C", "opt-level=3", "-C", "target-cpu=native", "--edition", "2021", str(src), "-o", str(exe)])
    return exe


def system_cc() -> str:
    """The system's own C compiler, for --system-cc: $CC, else the first of
    cc, gcc and clang found (a check that the C baseline, built by the
    Clang inside mimic, is not a weak one)."""
    for c in [os.environ.get("CC", "")] + ["cc", "gcc", "clang"]:
        if c and shutil.which(c):
            return shutil.which(c)
    raise RuntimeError("--system-cc: no C compiler found ($CC, cc, gcc or clang)")


def first_line(cmd) -> str:
    """The first line a command prints (its version), or '' when it cannot run."""
    try:
        r = subprocess.run(cmd, capture_output=True, text=True, timeout=30)
        return ((r.stdout or r.stderr).strip().splitlines() or [""])[0].strip()
    except (OSError, subprocess.SubprocessError):
        return ""


def setup(runs: int, heldout: bool, with_system_cc: bool) -> dict:
    """What a result was measured with, published next to it (as SPEC's run
    rules ask): the machine, the software and the method."""
    cpu, _ = machine()
    mem = 0.0
    try:
        if Path("/proc/meminfo").exists():
            mem = int(Path("/proc/meminfo").read_text().split()[1]) / 1024 / 1024
        elif sys.platform == "darwin":
            mem = int(first_line(["sysctl", "-n", "hw.memsize"]) or 0) / 1024**3
    except (OSError, ValueError):
        pass
    cpu_flag = "-march=native" if platform.machine() in ("x86_64", "AMD64") else "-mcpu=native"
    commit = os.environ.get("GITHUB_SHA", "") or first_line(["git", "-C", str(ROOT), "rev-parse", "HEAD"])
    d = {
        "date": time.strftime("%Y-%m-%d %H:%M UTC", time.gmtime()),
        "cpu": cpu,
        "cores": os.cpu_count(),
        "memory_gb": round(mem, 1),
        "os": f"{platform.system()} {platform.release()} ({platform.version()[:80]})",
        "runner": os.environ.get("BENCH_MACHINE", "") or ("GitHub-hosted runner (shared)" if os.environ.get("GITHUB_ACTIONS") else "local"),
        "commit": commit[:12],
        "mimic": first_line([mimic_exe(), "--version"]),
        "c": f"{first_line([mimic_exe(), 'cc', '--version'])}, -O3 {cpu_flag}",
        "python": platform.python_version(),
        "method": (f"each program checked once (the warm-up), then its versions timed in turns, at least {runs} rounds and until each has run {SPAN:g} s (at most {MOST_RUNS} rounds); one core is MIMIC_THREADS=1"
                   if heldout else f"best of {runs} runs after a warm-up"),
    }
    if not heldout:
        d["rust"] = first_line(["rustc", "--version"]) + ", -C opt-level=3 -C target-cpu=native"
    if with_system_cc:
        d["system_c"] = f"{first_line([system_cc(), '--version'])}, -O3 {cpu_flag}"
    return d


def median(xs: list) -> float:
    xs = sorted(xs)
    n = len(xs)
    return xs[n // 2] if n % 2 else (xs[n // 2 - 1] + xs[n // 2]) / 2


# bootstrap resamples behind each confidence interval, from a fixed seed so
# the same times always give the same interval
RESAMPLES = 2000


def stats(rounds: dict, num: str, den: str) -> tuple[dict, tuple | None]:
    """The ratio num/den taken round by round (both timed in the same round,
    seconds apart): for each program its rounds, median and 95% confidence
    interval of the median (percentile bootstrap), and the geometric mean of
    the medians with its own 95% interval (each program's rounds resampled
    together): ({name: (n, median, lo, hi)}, (gm, lo, hi) or None)."""
    import random
    rng = random.Random(0)
    ratios = {}
    for name, rs in rounds.items():
        r = [x[num] / x[den] for x in rs if num in x and den in x and x[den] > 0]
        if r:
            ratios[name] = r
    per = {}
    for name, r in ratios.items():
        meds = sorted(median(rng.choices(r, k=len(r))) for _ in range(RESAMPLES))
        per[name] = (len(r), median(r), meds[int(0.025 * RESAMPLES)], meds[int(0.975 * RESAMPLES) - 1])
    if not ratios:
        return per, None
    gm = lambda ms: math.exp(sum(math.log(m) for m in ms) / len(ms))
    gms = sorted(gm([median(rng.choices(r, k=len(r))) for r in ratios.values()]) for _ in range(RESAMPLES))
    return per, (gm([median(r) for r in ratios.values()]), gms[int(0.025 * RESAMPLES)], gms[int(0.975 * RESAMPLES) - 1])


def platform_id() -> str:
    """linux-x86_64, macos-arm64, windows-x86_64, …"""
    system = {"darwin": "macos", "win32": "windows"}.get(sys.platform, "linux" if sys.platform.startswith("linux") else sys.platform)
    arch = {"amd64": "x86_64", "aarch64": "arm64"}.get(platform.machine().lower(), platform.machine().lower())
    return f"{system}-{arch}"


def rss_mb(pid: int) -> float:
    """The resident memory of a running process, in MB (0 when unknown)."""
    try:
        if sys.platform.startswith("linux"):
            with open(f"/proc/{pid}/status") as f:
                for line in f:
                    if line.startswith("VmRSS:"):
                        return int(line.split()[1]) / 1024
            return 0.0
        if WINDOWS:
            out = subprocess.run(["tasklist", "/FI", f"PID eq {pid}", "/FO", "CSV", "/NH"], capture_output=True, text=True).stdout
            field = out.strip().split('","')[-1].strip('"').replace(",", "").replace(".", "").split()[0]
            return int(field) / 1024
        out = subprocess.run(["ps", "-o", "rss=", "-p", str(pid)], capture_output=True, text=True).stdout.strip()
        return int(out) / 1024 if out else 0.0
    except (OSError, ValueError, IndexError):
        return 0.0


# the held-out set: a run over this much memory is stopped (a runner that
# runs out of memory is shut down, losing every result)
MAX_MB = 4096


def run_capped(cmd, env: dict, timeout: float | None, max_mb: float) -> str:
    """Runs `cmd` and returns what it printed; stops it past `timeout`
    seconds (TimeoutExpired) or `max_mb` of memory (RuntimeError)."""
    p = subprocess.Popen(cmd, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True, env=env)
    out: list[str] = []
    reader = threading.Thread(target=lambda: out.append(p.communicate()[0]), daemon=True)
    reader.start()
    t0 = time.perf_counter()
    every = 0.1 if sys.platform.startswith("linux") else 0.5
    while reader.is_alive():
        reader.join(every)
        if not reader.is_alive():
            break
        if rss_mb(p.pid) > max_mb:
            p.kill()
            reader.join()
            raise RuntimeError(f"{Path(cmd[0]).name}: used over {max_mb} MB of memory")
        if timeout is not None and time.perf_counter() - t0 > timeout:
            p.kill()
            reader.join()
            raise subprocess.TimeoutExpired(cmd, timeout)
    if p.returncode != 0:
        raise RuntimeError(f"{Path(cmd[0]).name} failed (exit status {p.returncode})")
    return out[0] if out else ""


def time_runs(exe: Path, env: dict, runs: int, expected: str, limit: float | None = None, max_mb: float | None = None) -> float:
    """Best wall-clock time in seconds, after one warm-up that also checks
    the output; infinite when a run takes longer than `limit` seconds. With
    `max_mb`, a run over that much memory is stopped (RuntimeError)."""
    go = runner(exe, env, limit, max_mb)
    try:
        got = go().strip()
    except subprocess.TimeoutExpired:
        return float("inf")
    if got != expected:
        raise RuntimeError(f"{exe.name}: printed {got!r}, expected {expected!r}")
    best = float("inf")
    for _ in range(runs):
        t0 = time.perf_counter()
        try:
            go()
        except subprocess.TimeoutExpired:
            continue
        best = min(best, time.perf_counter() - t0)
    return best


# server benchmarks: requests, keep-alive connections, requests per write
LOAD = {"port": 18432, "conns": 64, "requests": 400000, "depth": 16}


def wait_port(port: int, proc, seconds: float = 10.0) -> None:
    t0 = time.perf_counter()
    while time.perf_counter() - t0 < seconds:
        if proc.poll() is not None:
            raise RuntimeError(f"the server exited ({proc.returncode})")
        try:
            with socket.create_connection(("127.0.0.1", port), timeout=0.2):
                return
        except OSError:
            time.sleep(0.05)
    raise RuntimeError("the server did not start listening")


def runner(exe: Path, env: dict, limit: float | None = None, max_mb: float | None = None):
    """A function that runs `exe` once and returns what it printed (see
    time_runs)."""
    if max_mb:
        return lambda: run_capped([str(exe)], {**os.environ, **env}, limit, max_mb)
    return lambda: run([str(exe)], env={**os.environ, **env}, timeout=limit).stdout


def check_run(exe: Path, env: dict, expected: str, limit: float | None = None, max_mb: float | None = None) -> bool:
    """One run of `exe` (a warm-up) that must print `expected` (else
    RuntimeError); False when it takes longer than `limit` seconds."""
    try:
        got = runner(exe, env, limit, max_mb)().strip()
    except subprocess.TimeoutExpired:
        return False
    if got != expected:
        raise RuntimeError(f"{exe.name}: printed {got!r}, expected {expected!r}")
    return True


def time_turns(sides: dict, runs: int, limit: float | None = None, max_mb: float | None = None, rounds: list | None = None) -> dict:
    """{key: (exe, env)}, each already checked, timed in turns (one run of
    each, the order turning each round, so every side meets the same
    machine and the same moments) until each has run for SPAN seconds (at
    least `runs` rounds, at most MOST_RUNS): {key: best seconds}, infinite
    for a side whose run went over `limit` seconds. Timed side by side, as
    the gate times; one after the other, the best of 3 runs of 30 to 60 ms
    moved 20 to 40% between runs on the shared macOS runners, C and Mimic
    each catching a different slow moment. With `rounds`, each round's
    times ({key: seconds}) are appended to it: the medians and confidence
    intervals of the held-out report come from them (stats)."""
    keys = list(sides)
    gos = {k: runner(exe, env, limit, max_mb) for k, (exe, env) in sides.items()}
    best = {k: float("inf") for k in keys}
    done, want = 0, runs
    while done < want:
        turn = keys[done % len(keys):] + keys[:done % len(keys)]
        got = {}
        for k in turn:
            if best[k] == float("inf") and done > 0:
                continue
            t0 = time.perf_counter()
            try:
                gos[k]()
            except subprocess.TimeoutExpired:
                continue
            got[k] = time.perf_counter() - t0
            best[k] = min(best[k], got[k])
        if rounds is not None:
            rounds.append(got)
        done += 1
        if done == runs:
            shortest = min((t for t in best.values() if t != float("inf")), default=SPAN)
            want = max(runs, min(MOST_RUNS, math.ceil(SPAN / max(shortest, 1e-3))))
    return best


def time_server(exe: Path, load: Path, env: dict, runs: int, expected: str, limit: float | None = None) -> float:
    """Best load-generator time against a running server (a warm-up
    first); infinite when a load takes longer than `limit` seconds."""
    proc = subprocess.Popen([str(exe)], env={**os.environ, **env}, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    try:
        wait_port(LOAD["port"], proc)
        args = [str(load), str(LOAD["port"]), str(LOAD["conns"]), str(LOAD["requests"]), str(LOAD["depth"]), expected]
        best = float("inf")
        for i in range(runs + 1):
            try:
                t = float(run(args, timeout=limit).stdout.strip())
            except subprocess.TimeoutExpired:
                return float("inf")
            if i:
                best = min(best, t)
        return best
    finally:
        proc.kill()
        proc.wait()


def main() -> int:
    global SPAN, MOST_RUNS
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("names", nargs="*", help="benchmarks to run (default: all)")
    ap.add_argument("--runs", type=int, default=5)
    ap.add_argument("--history", default=str(HERE / "history.jsonl"), help="where to append this run's times ('' for nowhere)")
    ap.add_argument("--json", default="", help="also write this run's times to this JSON file")
    ap.add_argument("--noise", type=int, default=0, metavar="N", help="the gate's comparison with the same compiler on both sides, N times: the noise behind each tolerance (bench/noise/<platform>.json)")
    ap.add_argument("--machine", action="store_true", help="measure this machine's limits again (and only that, without benchmark names)")
    ap.add_argument("--gate", default="", metavar="OLD", help="the speed gate: compare Mimic as built here with the mimic at OLD, on this machine, in turns")
    ap.add_argument("--settle", default="", metavar="OLD", help="settle a tie by wall time: the named benchmarks built with the mimic at OLD and as built here, timed in turns on one core, each one's median and 95%% confidence interval (a machine of its own: aws-settle.yml)")
    ap.add_argument("--new-env", default="", metavar="SETTINGS", help="with --settle: VAR=value settings (space-separated) for building the side after: the same compiler on both sides then compares a switch")
    ap.add_argument("--inject", action="store_true", help="with --gate: build the new side without LLVM's optimizer (the gate must fail)")
    ap.add_argument("--shard", default="", metavar="I/N", help="only every N-th benchmark, starting with the I-th (from 0): CI splits the gate across machines")
    ap.add_argument("--heldout", action="store_true", help="the held-out set (bench/heldout/) instead of the corpus: never used for tuning, measured at every 0.4 release")
    ap.add_argument("--system-cc", action="store_true", help="with --heldout: also build C with the system's compiler ($CC, cc, gcc or clang) and report Mimic against it")
    ap.add_argument("--span", type=float, default=0.0, metavar="S", help=f"time each benchmark in turns until each side has run S seconds (default {SPAN:g}); a release measurement uses more")
    ap.add_argument("--verify-opt", action="store_true", help="build each Mimic version with `mimic build --verify-opt` and check its output on one core and on all (nothing timed)")
    ap.add_argument("--most-runs", type=int, default=0, metavar="N", help=f"at most N rounds per benchmark (default {MOST_RUNS})")
    a = ap.parse_args()
    SPAN = a.span or SPAN
    MOST_RUNS = a.most_runs or MOST_RUNS
    if a.system_cc:
        try:
            system_cc()
        except RuntimeError as e:
            print(f"{e}; measuring without it")
            a.system_cc = False
    OUT.mkdir(exist_ok=True)
    if a.machine:
        limits(fresh=True)
        if not a.names:
            return 0
    root = HERE / "heldout" if a.heldout else HERE
    benches = sorted(p for p in root.iterdir() if (p / "expected.txt").exists())
    if a.names:
        benches = [b for b in benches if b.name in a.names]
    if a.shard:
        i, n = map(int, a.shard.split("/"))
        benches = benches[i::n]
        print(f"shard {i}/{n}: {' '.join(b.name for b in benches)}")
    if a.verify_opt:
        return verify_opt(benches)
    if a.noise:
        return noise(benches, a.runs, a.noise)
    if a.gate:
        return gate(benches, Path(a.gate), a.runs, a.inject)
    if a.settle:
        if not a.names:
            print("error: --settle needs the benchmarks to time", file=sys.stderr)
            return 2
        return settle(benches, Path(a.settle), a.runs, dict(kv.split("=", 1) for kv in a.new_env.split()))
    if a.heldout:
        failures: list = []
        rounds: dict = {}
        rows = measure(benches, a.runs, failures, rounds, a.system_cc)
        # (names shared with the corpus: kept out of its history and results)
        report(rows, a.runs, "", a.json, "results-heldout.md", heldout=True, failures=failures, rounds=rounds, with_system_cc=a.system_cc)
        return 1 if failures else 0
    rows = measure(benches, a.runs)
    report(rows, a.runs, a.history, a.json)
    return 0


def measure(benches, runs: int, failures: list | None = None, rounds: dict | None = None, with_system_cc: bool = False):
    """Build, check and time every version of each benchmark: [(name, {lang: seconds})].
    With `failures` (the held-out set), a version that does not build, prints
    the wrong output or runs over 5 minutes is listed there and the run goes
    on; otherwise it stops the run. With `rounds`, each held-out program's
    rounds of times go into it ({name: [{key: seconds}]}); with
    `with_system_cc`, C is also built by the system's compiler ("c-system")."""
    one = {"MIMIC_THREADS": "1", "TOKIO_WORKER_THREADS": "1"}
    rows = []
    for b in benches:
        expected = (b / "expected.txt").read_text(encoding="utf-8").strip()
        times = {}
        load = None
        if (b / "load").is_dir():
            if not shutil.which("rustc"):
                print(f"  {b.name}: skipped (the load generator needs Rust)")
                continue
            load = OUT / f"{b.name}-load{EXE}"
            run(["rustc", "-C", "opt-level=3", "--edition", "2024", str(b / "load" / "main.rs"), "-o", str(load)])
        limit = 300 if failures is not None else None
        cap = MAX_MB if failures is not None else None
        timed = (lambda exe, env: time_server(exe, load, env, runs, expected)) if load else (lambda exe, env: time_runs(exe, env, runs, expected, limit, cap))
        # the held-out set: each version checked here (its warm-up), then
        # all timed in turns (time_turns)
        turns = failures is not None and load is None
        sides = {}
        langs = [("c", "main.c")] + ([("c-system", "main.c")] if with_system_cc and turns else []) + [("rust", "main.rs"), ("rayon", "rayon"), ("mimic", "main.mim")]
        for lang, file in langs:
            src = b / file
            if lang == "rust" and (b / "rust" / "Cargo.toml").exists():
                src = b / "rust"
            if not src.exists() or (lang == "rayon" and not (src / "Cargo.toml").exists()):
                continue
            # the C HTTP server is written for epoll and kqueue
            if WINDOWS and lang == "c" and load:
                continue
            try:
                exe = build(lang, src, b.name)
                if exe is None:
                    continue
                print(f"  {b.name:<16} {lang:<8}", end="", flush=True)
                if turns:
                    env = {} if lang == "rayon" else one
                    if not check_run(exe, env, expected, limit, cap):
                        raise RuntimeError(f"{b.name} ({lang}): a run took over {limit} s")
                    sides[lang] = (exe, env)
                    if lang == "mimic":
                        sides["mimic-all"] = (exe, {})
                    print(" checked")
                    continue
                # Rayon is the parallel version: all cores
                times[lang] = timed(exe, {} if lang == "rayon" else one)
                if lang == "mimic":
                    times["mimic-all"] = timed(exe, {})
                    print(f" {times['mimic']:.3f} s (1 core), {times['mimic-all']:.3f} s (all cores)")
                elif lang == "rayon":
                    print(f" {times[lang]:.3f} s (all cores)")
                else:
                    print(f" {times[lang]:.3f} s")
                if failures is not None and any(t == float("inf") for t in times.values()):
                    raise RuntimeError(f"{b.name} ({lang}): a run took over {limit} s")
            except RuntimeError as e:
                if lang == "c-system":
                    # a comparison, not part of the measure: left out
                    print(f"  {b.name:<16} {lang:<8} left out: {str(e).strip().splitlines()[0][:200]}")
                    sides.pop(lang, None)
                    continue
                if failures is None:
                    raise
                print(f"  {b.name:<16} {lang:<6} FAILED")
                failures.append((b.name, lang, str(e).strip().splitlines()[0][:300]))
                times = {k: v for k, v in times.items() if v != float("inf") and not k.startswith(lang)}
        if sides:
            rs: list = []
            got = time_turns(sides, runs, limit, cap, rs)
            if rounds is not None:
                rounds[b.name] = rs
            for k, t in got.items():
                if t == float("inf"):
                    lang = "mimic" if k.startswith("mimic") else k
                    print(f"  {b.name:<16} {lang:<6} FAILED")
                    failures.append((b.name, lang, f"{b.name} ({lang}): a run took over {limit} s"))
                else:
                    times[k] = t
            print(f"  {b.name:<16} " + ", ".join(f"{k} {t:.3f} s" for k, t in got.items()))
        rows.append((b.name, times))
    return rows


def verify_opt(benches) -> int:
    """`--verify-opt`: every benchmark's Mimic version built with `mimic
    build --verify-opt` (each optimisation checking what it assumes, the IR
    verified after every pass) and run once on one core and once on all,
    its output checked (a server's through its load generator, which checks
    every response). Nothing is timed. Lists what failed; returns the exit
    code."""
    failed, done = [], 0
    for b in benches:
        src = b / "main.mim"
        if not src.exists():
            continue
        expected = (b / "expected.txt").read_text(encoding="utf-8").strip()
        t0 = time.perf_counter()
        try:
            r = run([mimic_exe(), "build", "--verify-opt", str(src), "--emit-json"], timeout=900)
            exe = Path(json.loads(r.stdout)["artifacts"][0]["path"])
            if (b / "load").is_dir():
                if not shutil.which("rustc"):
                    print(f"  {b.name:<16} skipped (the load generator needs Rust)", flush=True)
                    continue
                load = OUT / f"{b.name}-load{EXE}"
                if not load.exists():
                    run(["rustc", "-C", "opt-level=3", "--edition", "2024", str(b / "load" / "main.rs"), "-o", str(load)])
                time_server(exe, load, {}, 1, expected, 300)
            else:
                for env in ({"MIMIC_THREADS": "1", "TOKIO_WORKER_THREADS": "1"}, {}):
                    if not check_run(exe, env, expected, 300):
                        raise RuntimeError(f"a run took over 300 s ({'one core' if env else 'all cores'})")
        except (RuntimeError, subprocess.SubprocessError, ValueError, KeyError, IndexError) as e:
            text = str(e).strip()
            print(f"  {b.name:<16} FAILED\n{text[-3000:]}", flush=True)
            failed.append((b.name, text.splitlines()[-1][:300] if text else "?"))
            continue
        done += 1
        print(f"  {b.name:<16} ok ({time.perf_counter() - t0:.1f} s)", flush=True)
    print(f"\n--verify-opt: {done} benchmark(s) built and run with their output checked, {len(failed)} failed")
    for n, why in failed:
        print(f"  {n}: {why}")
    return 1 if failed else 0


def machine() -> tuple[str, float]:
    """This machine's CPU model, and the load average now."""
    load = os.getloadavg()[0] if hasattr(os, "getloadavg") else 0.0
    try:
        cpu = subprocess.run(["sysctl", "-n", "machdep.cpu.brand_string"], capture_output=True, text=True).stdout.strip()
    except OSError:
        cpu = ""
    if not cpu and Path("/proc/cpuinfo").exists():
        cpu = next((l.split(":", 1)[1].strip() for l in Path("/proc/cpuinfo").read_text(encoding="utf-8").splitlines() if l.startswith("model name")), "")
    return cpu or platform.processor() or platform.machine(), load


def wall(cmds) -> float:
    """Seconds for these commands, all started at once, to finish."""
    t0 = time.perf_counter()
    procs = [subprocess.Popen(c, stdout=subprocess.DEVNULL) for c in cmds]
    if any(p.wait() != 0 for p in procs):
        raise RuntimeError(f"{cmds[0][0]} failed")
    return time.perf_counter() - t0


def limits(fresh: bool = False) -> dict:
    """The machine's limits: peak floating-point operations a second and
    memory bandwidth, on one core and on all (all: one copy per core at
    once). Each is timed at two sizes, the difference taking start-up
    away; best of 5. Kept per machine in bench/target/. A share above
    100% means hardware beyond the CPU's vector units did the work (such
    as Apple's matrix unit), or a busy machine measured its limits low."""
    cpu, _ = machine()
    cores = os.cpu_count() or 1
    path = OUT / f"machine-{platform_id()}.json"
    if not fresh and path.exists():
        try:
            m = json.loads(path.read_text(encoding="utf-8"))
            if m.get("cpu") == cpu and m.get("cores") == cores:
                return m
        except ValueError:
            pass
    print("measuring this machine's limits (bench/machine)")
    peak = build("c", HERE / "machine" / "peak.c", "machine-peak")
    stream = build("c", HERE / "machine" / "stream.c", "machine-stream")

    def rate(cmd, small, large, work_per_step, copies):
        best = float("inf")
        for _ in range(5):
            dt = wall([cmd(large)] * copies) - wall([cmd(small)] * copies)
            best = min(best, dt) if dt > 0 else best
        return work_per_step * (large - small) * copies / best

    # peak: accumulators × lanes × 2 operations per round (the probe says)
    flops = int(run([str(peak), "w"]).stdout)
    rounds = 2_000_000
    while wall([[str(peak), str(rounds)]]) < 0.25 and rounds < 1 << 34:
        rounds *= 2
    p_cmd = lambda r: [str(peak), str(r)]
    m = {"cpu": cpu, "cores": cores, "platform": platform_id(), "date": time.strftime("%Y-%m-%d")}
    m["flops_1"] = rate(p_cmd, rounds // 4, rounds, flops, 1)
    m["flops_all"] = rate(p_cmd, rounds // 4, rounds, flops, cores)
    # bandwidth: 24 bytes per element per round; arrays far beyond the caches
    n1, nall = 1 << 24, 1 << 22
    m["bytes_1"] = rate(lambda r: [str(stream), str(n1), str(r)], 2, 12, 24 * n1, 1)
    m["bytes_all"] = rate(lambda r: [str(stream), str(nall), str(r)], 2, 12, 24 * nall, cores)
    path.write_text(json.dumps(m, indent=1) + "\n", encoding="utf-8")
    print(f"  peak {m['flops_1'] / 1e9:.1f} GFLOP/s on one core, {m['flops_all'] / 1e9:.1f} on all {cores}")
    print(f"  memory {m['bytes_1'] / 1e9:.1f} GB/s on one core, {m['bytes_all'] / 1e9:.1f} on all {cores}")
    return m


def shares(rows) -> list:
    """For benchmarks with a meta.json: the share of the machine's limit
    each version reached, [(name, bound, {lang: share})]."""
    out = []
    m = None
    for name, t in rows:
        f = HERE / name / "meta.json"
        if not f.exists():
            continue
        meta = json.loads(f.read_text(encoding="utf-8"))
        bound = meta.get("bound")
        if bound not in ("compute", "memory"):
            continue
        m = m or limits()
        work = meta["flops"] if bound == "compute" else meta["bytes"]
        key = "flops" if bound == "compute" else "bytes"
        got = {}
        for lang in ("c", "rust", "mimic", "rayon", "mimic-all"):
            if lang in t and t[lang] > 0:
                limit = m[f"{key}_all"] if lang in ("rayon", "mimic-all") else m[f"{key}_1"]
                got[lang] = work / t[lang] / limit
        out.append((name, bound, got))
    return out


def report(rows, runs: int, history: str, json_out: str, out: str = "results.md", heldout: bool = False, failures: list | None = None, rounds: dict | None = None, with_system_cc: bool = False) -> None:
    """results.md, the table on the terminal, the history, and JSON if asked."""
    c = lambda t, k: f"{t[k]:.3f} s ({t[k] / t['c']:.2f}×)" if k in t and "c" in t else (f"{t[k]:.3f} s" if k in t else "—")
    cpu, load = machine()
    setup_d = setup(runs, heldout, with_system_cc)
    lines = [
        "# Benchmark results",
        "",
        f"{cpu}, {platform.system()} {platform.release()}, {os.cpu_count()} cores, load average {load:.1f} at the end.",
        (f"Best of at least {runs} runs after a warm-up, the versions timed in turns until each has run {SPAN:.0f} s; the ratio is to C (below 1.0 is faster than C)." if heldout else f"Best of {runs} runs after a warm-up; the ratio is to C (below 1.0 is faster than C)."),
        "C and Rust run their straightforward (sequential) versions on one core; Rust + Rayon is the parallel Rust version on all cores.",
        "",
        "| Benchmark | C | Rust | Mimic, 1 core | Rust + Rayon, all cores | Mimic, all cores |",
        "|---|---|---|---|---|---|",
    ]
    for name, t in rows:
        cc = f"{t['c']:.3f} s" if "c" in t else "—"  # (ui: Mimic only)
        lines.append(f"| {name} | {cc} | {c(t, 'rust')} | {c(t, 'mimic')} | {c(t, 'rayon')} | {c(t, 'mimic-all')} |")
    table = len(lines)
    if heldout:
        # the stage's measure: Mimic on one core against C, geometric mean and worst
        rs = sorted(((t["mimic"] / t["c"], n) for n, t in rows if "mimic" in t and "c" in t), reverse=True)
        if rs:
            gm = math.exp(sum(math.log(r) for r, _ in rs) / len(rs))
            lines += ["", f"Held-out set, Mimic on one core against C: geometric mean {gm:.2f}× over {len(rs)} programs; slowest {', '.join(f'{n} {r:.2f}×' for r, n in rs[:5])}."]
        if rounds:
            # the same measure from every round, not only the best: the
            # ratio taken in each round (C and Mimic seconds apart), its
            # median and a 95% confidence interval
            per, g = stats(rounds, "mimic", "c")
            if g:
                lines += ["", f"Every round, not only the best: the geometric mean of each program's median ratio is {g[0]:.2f}× (95% confidence interval {g[1]:.2f}–{g[2]:.2f}×, bootstrap over the rounds)."]
            sys_per, sys_g = stats(rounds, "mimic", "c-system") if with_system_cc else ({}, None)
            base_per, base_g = stats(rounds, "c", "c-system") if with_system_cc else ({}, None)
            if sys_g and base_g:
                lines += ["", f"Against the system's C compiler ({setup_d.get('system_c', '')}): Mimic {sys_g[0]:.2f}× (95% CI {sys_g[1]:.2f}–{sys_g[2]:.2f}×); the baseline C against it {base_g[0]:.2f}× (95% CI {base_g[1]:.2f}–{base_g[2]:.2f}×; below 1 means the baseline C is the faster)."]
            head = "| Program | Rounds | Best ratio | Median ratio | 95% CI |" + (" Against the system's C (median) |" if sys_per else "")
            lines += ["", "### Each program, every round", "", head, "|---|---|---|---|---|" + ("---|" if sys_per else "")]
            best = {n: t["mimic"] / t["c"] for n, t in rows if "mimic" in t and "c" in t}
            for name, (n, med, lo, hi) in sorted(per.items()):
                extra = f" {sys_per[name][1]:.2f}× |" if name in sys_per else (" — |" if sys_per else "")
                b = f"{best[name]:.2f}×" if name in best else "—"
                lines.append(f"| {name} | {n} | {b} | {med:.2f}× | {lo:.2f}–{hi:.2f}× |{extra}")
        if failures:
            lines += ["", f"Failed ({len(failures)}):", ""] + [f"* `{n}` ({lang}): {why}" for n, lang, why in failures]
    sh = [] if heldout else shares(rows)
    if sh:
        m = limits()
        pct = lambda d, k: f"{d[k] * 100:.0f}%" if k in d else "—"
        lines += [
            "",
            "## Share of the machine",
            "",
            f"What each version reached of this machine's limit: peak {m['flops_1'] / 1e9:.1f} GFLOP/s on one core and {m['flops_all'] / 1e9:.1f} on all; memory {m['bytes_1'] / 1e9:.1f} GB/s on one core and {m['bytes_all'] / 1e9:.1f} on all (bench/machine).",
            "",
            "| Benchmark | Limited by | C | Rust | Mimic, 1 core | Rust + Rayon, all cores | Mimic, all cores |",
            "|---|---|---|---|---|---|---|",
        ]
        for name, bound, d in sh:
            lines.append(f"| {name} | {bound} | {pct(d, 'c')} | {pct(d, 'rust')} | {pct(d, 'mimic')} | {pct(d, 'rayon')} | {pct(d, 'mimic-all')} |")
    labels = {"date": "Date", "runner": "Machine", "cpu": "CPU", "cores": "Cores", "memory_gb": "Memory (GB)", "os": "Operating system", "commit": "Commit",
              "mimic": "Mimic", "c": "C (the baseline)", "system_c": "The system's C", "rust": "Rust", "python": "Python (the runner)", "method": "Method"}
    lines += ["", "## How this was measured", "", "| | |", "|---|---|"] + [f"| {labels[k]} | {str(v).replace('|', '/')} |" for k, v in setup_d.items()]
    (HERE / out).write_text("\n".join(lines) + "\n", encoding="utf-8")
    print("\n".join(lines[6:]))
    if json_out:
        Path(json_out).write_text(json.dumps({"platform": platform_id(), "cpu": cpu, "cores": os.cpu_count(), "runs": runs, "setup": setup_d, "results": {n: t for n, t in rows}, "rounds": rounds or None, "machine": limits() if sh else None, "shares": {n: {"bound": b, **d} for n, b, d in sh}}, indent=1) + "\n", encoding="utf-8")
    if history:
        record(Path(history), cpu, runs, load, rows)


# at least 5%: two builds of the same code differ by a few percent (where
# the code lands in memory), which one binary measured twice cannot show
LOWEST, HIGHEST, DEFAULT = 0.05, 0.25, 0.10
# the gate times a benchmark until each side has run this long (seconds),
# in at most MOST_RUNS runs
SPAN, MOST_RUNS = 1.0, 30
# the old side's runs stop after OLD_TIMES times the new side's time (at
# least OLD_CAP seconds): a release pull request measures against main,
# whose compiler can be hundreds of times slower on a newer benchmark, and
# such a benchmark cannot fail the gate. Neither can one whose old side is
# FAR times slower, so it is not timed further.
OLD_CAP, OLD_TIMES, FAR = 5.0, 10, 2.0


def tolerance(name: str, key: str) -> tuple[float, bool]:
    """Twice the noise measured on this platform, within 5% … 25%, and
    whether the benchmark is gated here: one whose noise needs more than
    25% is measured and reported but cannot fail the gate (no tolerance
    would tell its slowdowns from its noise)."""
    f = HERE / "noise" / f"{platform_id()}.json"
    try:
        spread = json.loads(f.read_text(encoding="utf-8"))["benchmarks"][name][key]["spread"]
    except (OSError, ValueError, KeyError):
        return DEFAULT, True
    return min(HIGHEST, max(lowest(key), 2 * spread)), 2 * spread <= HIGHEST


def lowest(key: str) -> float:
    """The least tolerance for a measurement. On all cores of the shared
    macOS runners (three cores, other jobs beside), a run-to-run swing of 10
    to 16% came and went on a different benchmark each time: six false
    alarms in one week (2026-11-18/19), where eight rounds on one machine
    measured 1 to 5%. The two real slowdowns the gate caught there in that
    week showed on one core (vm +11%, diff +18%). So all cores on macOS
    allow at least 15%."""
    return 0.15 if key == "mimic-all" and platform_id() == "macos-arm64" else LOWEST


PERF_EVENTS = ("instructions", "cycles", "cache-misses")


def perf_parse(text: str) -> dict:
    """{event: count} from `perf stat -x,` output; an event that was not
    counted is left out."""
    out = {}
    for line in text.splitlines():
        f = line.split(",")
        if len(f) > 2 and f[0].strip().isdigit():
            out[f[2].split(":")[0]] = int(f[0])
    return out


def perf_usable() -> bool:
    """Whether `perf stat` counts hardware events here (Linux with perf
    installed and permitted; many virtual machines have no counters)."""
    if not sys.platform.startswith("linux") or not shutil.which("perf"):
        return False
    try:
        p = subprocess.run(["perf", "stat", "-x,", "-e", "instructions,cycles", "--", "true"], capture_output=True, text=True, timeout=30)
    except (OSError, subprocess.SubprocessError):
        return False
    got = perf_parse(p.stderr)
    return p.returncode == 0 and (got.get("instructions", 0) > 0 or got.get("cycles", 0) > 0)


def perf_counters(exe: Path, env: dict, times: int = 2) -> dict | None:
    """The least of each counter over `times` runs of `exe`, or None when
    perf cannot count here."""
    best: dict = {}
    for _ in range(times):
        try:
            p = subprocess.run(["perf", "stat", "-x,", "-e", ",".join(PERF_EVENTS), "--", str(exe)], capture_output=True, text=True, env={**os.environ, **env}, timeout=120)
        except (OSError, subprocess.SubprocessError):
            return None
        got = perf_parse(p.stderr)
        if "instructions" not in got and "cycles" not in got:
            return None
        for k, v in got.items():
            best[k] = min(best.get(k, v), v)
    return best


# a wall-time slowdown this large counts whatever the counters say (it still
# has to repeat in the retests)
BIG = 0.30
VG_CPU = "x86-64-v3"  # what valgrind runs: AVX2, no AVX-512
VG_LIMIT = 400  # seconds a run under valgrind may take, else wall time decides


def valgrind_usable() -> bool:
    return sys.platform.startswith("linux") and shutil.which("valgrind") is not None


def valgrind_instructions(exe: Path, env: dict) -> dict | None:
    """What a run costs, counted by cachegrind with its cache and branch
    simulation (deterministic, so one run): {"instructions": Ir, "cost": Ir
    + 10 × L1 misses + 100 × last-level misses + 15 × branch mispredicts},
    the weights of a CPU's rough cycle costs (an L1 miss that hits the
    last level ~10 cycles, one that goes to memory ~100, a mispredict ~15).
    The instructions alone miss a slowdown in memory layout or branches
    (`bsearch` twice as slow with 2% more instructions). None when it fails
    or takes over VG_LIMIT seconds (a program too slow under valgrind)."""
    try:
        p = subprocess.run(["valgrind", "--tool=cachegrind", "--cache-sim=yes", "--branch-sim=yes", "--cachegrind-out-file=/dev/null", str(exe)], capture_output=True, text=True, env={**os.environ, **env}, timeout=VG_LIMIT)
    except (OSError, subprocess.SubprocessError):
        return None
    if p.returncode != 0:
        # a run that died (valgrind passes on the signal) counted only its start
        print(f"    valgrind: {exe.name} exited {p.returncode}: {p.stderr.strip().splitlines()[-1:] }", flush=True)
        return None
    got = {}
    for line in p.stderr.splitlines():
        if ": " not in line:
            continue
        name, rest = line.split("==", 2)[-1].split(":", 1)
        digits = rest.split()[0].replace(",", "") if rest.split() else ""
        if digits.isdigit():
            got[" ".join(name.split())] = int(digits)
    ir = got.get("I refs")
    if not ir:
        return None
    l1 = got.get("I1 misses", 0) + got.get("D1 misses", 0)
    ll = got.get("LLi misses", 0) + got.get("LLd misses", 0)
    return {"instructions": ir, "cost": ir + 10 * l1 + 100 * ll + 15 * got.get("Mispredicts", 0)}


def counters_of(exe: Path, env: dict) -> dict | None:
    return perf_counters(exe, env) if PERF_OK else valgrind_instructions(exe, env)


# On Linux with working counters the gate flags a benchmark only when the
# instructions or the cycles are over its tolerance too (wall time alone is
# runner noise). Set by gate(); the counters of the latest pair() for each
# (benchmark, key): {"instructions": (old, new), ...}.
USE_PERF = False
PERF_OK = False
COUNTERS: dict = {}


def counter_view(name: str, key: str, tol: float) -> tuple[bool | None, str]:
    """Whether the latest measurement's counters show a slowdown beyond
    `tol` (None: not measured), and a short text of them."""
    c = COUNTERS.get((name, key))
    if not c:
        return None, ""
    ratios = {e: n / o for e, (o, n) in c.items() if o}
    text = ", ".join(f"{e.replace('instructions', 'instr').replace('cache-misses', 'misses')} {(r - 1) * 100:+.0f}%" for e, r in ratios.items())
    return any(ratios.get(e, 0) > 1 + tol for e in ("instructions", "cycles", "cost")), text


def build_with(compiler: Path, src: Path, env: dict, side: str, extra: tuple = ()) -> Path:
    """The program built by `compiler`, copied to its own name (both
    compilers build to the same place)."""
    r = run([str(compiler), "build", str(src), *extra, "--emit-json"], env={**os.environ, **env})
    built = Path(json.loads(r.stdout)["artifacts"][0]["path"])
    own = OUT / f"{src.parent.name}-{side}{EXE}"
    shutil.copy2(built, own)
    return own


def pair(b: Path, old: Path, new: Path, runs: int, inject: bool) -> dict:
    """One benchmark built with both compilers and timed in turns:
    {"mimic": (old, new), "mimic-all": (old, new)} in seconds (best of; the
    old side infinite past its limit), or the reason there is nothing to
    compare: the old compiler cannot build it, or its build fails."""
    expected = (b / "expected.txt").read_text(encoding="utf-8").strip()
    load = None
    if (b / "load").is_dir():
        load = OUT / f"{b.name}-load{EXE}"
        if not load.exists():
            run(["rustc", "-C", "opt-level=3", "--edition", "2024", str(b / "load" / "main.rs"), "-o", str(load)])
    src = b / "main.mim"
    try:
        before = build_with(old, src, {}, "old")
    except RuntimeError:
        return "new: the old compiler cannot build it"
    exes = (before, build_with(new, src, {"MIMIC_DEBUG_DISABLE": "optimizer"} if inject else {}, "new"))
    once = (lambda exe, env, limit=None: time_server(exe, load, env, 1, expected, limit)) if load else (lambda exe, env, limit=None: time_runs(exe, env, 1, expected, limit))
    out = {}
    for key, env in (("mimic", {"MIMIC_THREADS": "1", "TOKIO_WORKER_THREADS": "1"}), ("mimic-all", {})):
        best = [float("inf"), float("inf")]
        done, want = 0, runs
        while done < want:
            best[1] = min(best[1], once(exes[1], env))
            try:
                best[0] = min(best[0], once(exes[0], env, max(OLD_CAP, OLD_TIMES * best[1])))
            except RuntimeError:
                # it crashed or printed something else: a bug the new
                # compiler fixed, not a time to compare
                return "the old build fails (a bug since fixed)"
            done += 1
            if best[0] > FAR * best[1]:
                break
            if done == runs:
                # a short benchmark is timed until each side has run for
                # SPAN seconds: the best of 3 runs of 50 ms still moved 20%
                want = max(runs, min(MOST_RUNS, math.ceil(SPAN / max(min(best), 1e-3))))
        out[key] = tuple(best)
        COUNTERS.pop((b.name, key), None)
        if USE_PERF and not load and best[0] < float("inf") and best[1] > (1 + tolerance(b.name, key)[0]) * best[0]:
            # wall time says slower: what do the counters say?
            if not PERF_OK:
                # valgrind has no AVX-512 (the host-specific build dies in
                # the runtime's start with SIGILL, and its few instructions
                # before that looked like a run): count a build for VG_CPU
                try:
                    vg = (build_with(old, src, {}, "old-vg", ("--cpu", VG_CPU)), build_with(new, src, {"MIMIC_DEBUG_DISABLE": "optimizer"} if inject else {}, "new-vg", ("--cpu", VG_CPU)))
                except RuntimeError:
                    vg = exes
            else:
                vg = exes
            old_c, new_c = counters_of(vg[0], env), counters_of(vg[1], env)
            print(f"    counted {b.name} ({key}): {vg[0]} {old_c}; {vg[1]} {new_c}", flush=True)
            if old_c and new_c:
                COUNTERS[(b.name, key)] = {e: (old_c[e], new_c[e]) for e in new_c if e in old_c}
    return out


# On Linux, where valgrind counts, a rise in a benchmark's instructions on
# one core over COUNT_TOL fails the gate by itself, whatever the wall time
# says: valgrind's counts of a program on one core are deterministic, so a
# change too small for wall time on a shared machine (1%) still shows. The
# threshold is far above the counts' measured run-to-run spread (the gate
# of #623, both compilers making the same code: 135 of 136 benchmarks the
# same to the instruction, the other 0.00006% apart; bsearch counted twice,
# 0.00006%) and below the 1% the self-check injects. The cost moved up to
# 1.6% between the same programs (its cache simulation sees where memory
# lands), so only the instructions fail by themselves.
COUNT_TOL = 0.005
ONE_CORE = {"MIMIC_THREADS": "1", "TOKIO_WORKER_THREADS": "1"}


def count_verdict(old_c: dict, new_c: dict) -> tuple[bool, float, float]:
    """(slower, instructions ratio, cost ratio) of two valgrind counts of
    one benchmark: slower when the instructions rose over COUNT_TOL."""
    ri = new_c["instructions"] / old_c["instructions"]
    rc = new_c["cost"] / old_c["cost"] if old_c.get("cost") else 1.0
    return ri > 1 + COUNT_TOL, ri, rc


def count_pair(b: Path, old: Path, new: Path, inject: bool):
    """valgrind's counts of one benchmark built by each compiler for VG_CPU
    and run on one core: (old, new), or the reason there are none."""
    if (b / "load").is_dir():
        return "a server (not counted)"
    src = b / "main.mim"
    try:
        o = build_with(old, src, {}, "old-count", ("--cpu", VG_CPU))
    except RuntimeError:
        return "the old compiler cannot build it"
    n = build_with(new, src, {"MIMIC_DEBUG_DISABLE": "optimizer"} if inject else {}, "new-count", ("--cpu", VG_CPU))
    oc, nc = valgrind_instructions(o, ONE_CORE), valgrind_instructions(n, ONE_CORE)
    if not oc or not nc:
        return f"not counted (a run failed or took over {VG_LIMIT} s under valgrind)"
    return oc, nc


def count_all(benches, old: Path, new: Path, inject: bool) -> dict:
    """count_pair for every benchmark, several at once (the counts do not
    depend on the machine's load; run after the timing): {name: result}."""
    from concurrent.futures import ThreadPoolExecutor

    def one(b):
        try:
            return b.name, count_pair(b, old, new, inject)
        except RuntimeError as e:
            return b.name, f"not counted: {str(e).strip().splitlines()[0][:200]}"

    todo = [b for b in benches if (b / "main.mim").exists()]
    with ThreadPoolExecutor(max(1, os.cpu_count() or 1)) as pool:
        out = {}
        for name, got in pool.map(one, todo):
            out[name] = got
            print(f"  counted {name}: {got}", flush=True)
    return out


def counter_selfcheck(new: Path) -> bool:
    """The counters must see a slowdown: `bsearch` built without LLVM's
    optimizer must count at least twice the instructions of the normal
    build. A counter that measures something else (a run that died at its
    start, a launcher) would let every slowdown through, so the gate fails
    instead. Where valgrind counts, also the smallest slowdown the gate
    must catch: the same build with about 1% more instructions
    (MIMIC_DEBUG_PAD, an empty loop the compiler keeps, its length from a
    first padded build) must count 0.8 to 1.2% more and fail count_verdict,
    and the normal build counted twice must count the same."""
    # (a copy: nothing keyed to the benchmark's own path may touch it)
    src = OUT / "selfcheck" / "main.mim"
    src.parent.mkdir(parents=True, exist_ok=True)
    shutil.copy2(HERE / "bsearch" / "main.mim", src)
    extra = () if PERF_OK else ("--cpu", VG_CPU)
    try:
        fast_exe = build_with(new, src, {}, "check-fast", extra)
        fast = counters_of(fast_exe, {"MIMIC_THREADS": "1"})
        slow = counters_of(build_with(new, src, {"MIMIC_DEBUG_DISABLE": "optimizer"}, "check-slow", extra), {"MIMIC_THREADS": "1"})
    except RuntimeError as e:
        print(f"counter self-check: {e}", flush=True)
        return False
    ok = bool(fast and slow and fast["instructions"] > 100_000 and slow["instructions"] >= 2 * fast["instructions"])
    print(f"counter self-check: bsearch {fast} -> without the optimizer {slow}: {'ok' if ok else 'FAILED, the counters do not see a slowdown'}", flush=True)
    if not ok or PERF_OK:
        return ok
    # the injected 1%
    try:
        again = counters_of(fast_exe, ONE_CORE)
        probe_turns = 1_000_000
        probe = counters_of(build_with(new, src, {"MIMIC_DEBUG_PAD": str(probe_turns)}, "check-probe", extra), ONE_CORE)
        per_turn = (probe["instructions"] - fast["instructions"]) / probe_turns
        turns = round(0.01 * fast["instructions"] / per_turn)
        padded = counters_of(build_with(new, src, {"MIMIC_DEBUG_PAD": str(turns)}, "check-pad", extra), ONE_CORE)
    except (RuntimeError, TypeError, KeyError, ZeroDivisionError) as e:
        print(f"counter self-check (1%): {e}", flush=True)
        return False
    if not again or not padded:
        print("counter self-check (1%): a run was not counted", flush=True)
        return False
    flagged, ri, rc = count_verdict(fast, padded)
    same = again["instructions"] == fast["instructions"]
    ok = flagged and 1.008 <= ri <= 1.012
    print(f"counter self-check (1%): {per_turn:.2f} instructions per turn of the pad, {turns} turns: instructions {(ri - 1) * 100:+.3f}%, cost {(rc - 1) * 100:+.3f}%: {'flagged, ok' if ok else 'FAILED, the gate does not fail a 1% rise'}; the normal build counted twice: {fast['instructions']} and {again['instructions']}{'' if same else ' (they differ)'}", flush=True)
    return ok


def gate(benches, old: Path, runs: int, inject: bool) -> int:
    """Mimic as built here against the mimic at `old`, benchmark by
    benchmark on this machine; slower beyond the tolerance in 2 of 3
    measurements, and again in 2 of 3 at the end of the run, fails. Where
    perf counts (Linux), a measurement is slower only if the instructions or
    the cycles are over the tolerance too; wall time alone is "noise?".
    Where valgrind counts instead (GitHub's Linux machines), every
    benchmark's instructions on one core are also counted, and a rise over
    COUNT_TOL fails by itself, whatever the wall time.
    Writes bench/gate.md; returns the exit code."""
    global USE_PERF, PERF_OK
    new = Path(mimic_exe())
    if not old.exists():
        print(f"error: no mimic at {old}", file=sys.stderr)
        return 2
    PERF_OK = perf_usable()
    USE_PERF = PERF_OK or valgrind_usable()
    if USE_PERF and not counter_selfcheck(new):
        return 1
    title = "the new side built without the optimizer" if inject else f"against {old}"
    how = "wall time confirmed by perf counters (instructions or cycles over the tolerance)" if PERF_OK else f"wall time confirmed by valgrind's counts (instructions, or cost = instructions + 10 L1 misses + 100 last-level misses + 15 branch mispredicts, over the tolerance); a wall-time slowdown over {BIG * 100:.0f}% that repeats counts alone; and, by itself, instructions on one core over {COUNT_TOL * 100:g}%" if USE_PERF else "wall time, confirmed again later (no perf counters or valgrind here)"
    lines = [f"## Speed gate ({platform_id()}, {title})", "", f"Slower means: {how}.", "", "| Benchmark | | Before | After | Change | Tolerance | Counters | |", "|---|---|---|---|---|---|---|---|"]

    def measure(b: Path, key: str, tol: float, runs: int):
        """(old, new, slower): slower is wall time over the tolerance and,
        when the counters were measured, they too (None: wall time alone,
        the counters unmeasured)."""
        o, n = pair(b, old, new, runs, inject)[key]
        over = n / o > 1 + tol
        counted, text = counter_view(b.name, key, tol)
        return o, n, over and (counted is not False or n / o > 1 + BIG), over, text

    failed, faster, suspects, noisy = [], [], [], []
    for b in benches:
        if not (b / "main.mim").exists():
            continue
        print(f"  {b.name}", flush=True)
        got = pair(b, old, new, runs, inject)
        if isinstance(got, str):
            lines.append(f"| {b.name} | | | | | | | {got} |")
            continue
        for key, (t_old, t_new) in got.items():
            where = "1 core" if key == "mimic" else "all cores"
            tol, gated = tolerance(b.name, key)
            change = t_new / t_old
            counted, text = counter_view(b.name, key, tol)
            verdict = "ok"
            if change > 1 + tol and not gated:
                verdict = "too noisy to gate here"
            elif change > 1 + tol:
                # measured twice more, with more runs: worse in 2 of 3 fails
                again = [measure(b, key, tol, runs + 2) for _ in range(2)]
                worse = (counted is not False or change > 1 + BIG) + sum(m[2] for m in again)
                wall = 1 + sum(m[3] for m in again)
                change = sorted([change, *(m[1] / m[0] for m in again)])[1]
                if worse >= 2:
                    verdict = "**slower**"
                    # confirmed at the end of the run, minutes later
                    suspects.append((b, key, tol, where, len(lines)))
                elif wall >= 2:
                    verdict = "noise? (wall time only, counters within tolerance)"
                    noisy.append(f"{b.name} ({where})")
                else:
                    verdict = "ok (noise)"
            elif change < 1 - tol:
                verdict = "faster"
                faster.append(f"{b.name} ({where})")
            limit = f"{tol * 100:.0f}%" if gated else "not gated"
            if t_old == float("inf"):
                cap = max(OLD_CAP, OLD_TIMES * t_new)
                lines.append(f"| {b.name} | {where} | over {cap:.0f} s | {t_new:.3f} s | over {cap / t_new:.0f}× faster | {limit} | | {verdict} |")
                continue
            lines.append(f"| {b.name} | {where} | {t_old:.3f} s | {t_new:.3f} s | {(change - 1) * 100:+.0f}% | {limit} | {text} | {verdict} |")
    # A benchmark slower here is measured 3 times more once every other has
    # run, minutes later: it fails only if slower in 2 of those 3 too. The
    # shared machines (macOS above all) slow down for a while now and then,
    # and the three measurements above, seconds apart, all fall into such a
    # spell; a real slowdown is still there minutes later.
    # (not in the self-check, where nearly everything is slower: it only
    # has to fail)
    for b, key, tol, where, at in suspects:
        if inject:
            failed.append(f"{b.name} ({where})")
            continue
        print(f"  {b.name} ({where}) again", flush=True)
        later = [measure(b, key, tol, runs + 2) for _ in range(3)]
        worse = sum(m[2] for m in later)
        mid = sorted(m[1] / m[0] for m in later)[1]
        if worse >= 2:
            failed.append(f"{b.name} ({where})")
            lines[at] = lines[at].replace("| **slower** |", f"| **slower** (again later: {(mid - 1) * 100:+.0f}%) |")
        else:
            noisy.append(f"{b.name} ({where})")
            lines[at] = lines[at].replace("| **slower** |", f"| ok (noise: {(mid - 1) * 100:+.0f}% later) |")
    # every benchmark's instructions on one core, counted (Linux, valgrind):
    # a rise over COUNT_TOL fails by itself (not with --inject, which wall
    # time fails already: builds without the optimizer under valgrind take
    # long)
    if USE_PERF and not PERF_OK and not inject:
        print("  counting instructions (valgrind, one core)", flush=True)
        counted = count_all(benches, old, new, inject)
        rows, ratios, skipped = [], [], []
        for name, got in counted.items():
            if isinstance(got, str):
                skipped.append(f"{name} ({got})")
                continue
            slower, ri, rc = count_verdict(*got)
            ratios.append((ri, name))
            if slower:
                failed.append(f"{name} (instructions {(ri - 1) * 100:+.2f}%)")
            if slower or abs(ri - 1) >= 0.001 or abs(rc - 1) >= 0.01:
                rows.append(f"| {name} | {got[0]['instructions']:,} | {got[1]['instructions']:,} | {(ri - 1) * 100:+.3f}% | {(rc - 1) * 100:+.2f}% | {'**slower**' if slower else 'faster' if ri < 1 - COUNT_TOL else 'ok'} |")
        lines += ["", f"### Instructions counted (valgrind, one core, {VG_CPU} builds)", "", f"A rise over {COUNT_TOL * 100:g}% fails by itself. {len(ratios)} benchmarks counted"]
        if ratios:
            same = sum(1 for r, _ in ratios if r == 1)
            hi, lo = max(ratios), min(ratios)
            lines[-1] += f": {same} the same to the instruction, the largest rise {(hi[0] - 1) * 100:+.3f}% ({hi[1]}), the largest fall {(lo[0] - 1) * 100:+.3f}% ({lo[1]})"
        lines[-1] += "."
        if rows:
            lines += ["", "| Benchmark | Before | After | Instructions | Cost | |", "|---|---|---|---|---|---|", *rows]
        if skipped:
            lines += ["", f"Not counted: {', '.join(skipped)}."]
    lines.append("")
    if failed:
        lines.append(f"**Slower:** {', '.join(failed)}.")
    if noisy:
        lines.append(f"Noise? (over the tolerance in wall time only, not failing): {', '.join(noisy)}.")
    if faster:
        lines.append(f"Faster: {', '.join(faster)}.")
    # a wall-time move the counts do not confirm, or a system with no
    # counts: settled, when it matters, on a machine of its own
    moved = sorted({x.split(" (")[0] for x in noisy + ([] if USE_PERF else failed)})
    if moved and not inject:
        lines.append(f"To settle these by wall time on a machine of its own (aws-settle.yml): a line `<commit after> <commit before> {','.join(moved)}` (full ids) in .github/aws-settle.request, merged into dev.")
    if not failed and not faster and not noisy:
        lines.append("Every benchmark is within its tolerance.")
    (HERE / "gate.md").write_text("\n".join(lines) + "\n", encoding="utf-8")
    print("\n" + "\n".join(lines))
    return 1 if failed else 0


# A settled move: the median new/old of a benchmark's rounds outside
# 1 ± SETTLE_TIE, its whole 95% confidence interval on that side too.
# Below that, on a machine of its own, the two are a tie.
SETTLE_TIE = 0.01


def settle(benches, old: Path, runs: int, new_env: dict | None = None) -> int:
    """A tie of the gate (instructions within COUNT_TOL, wall time moved on
    one system) settled by wall time: each benchmark built with the mimic
    at `old` and as built here, both checked, then timed in turns on one
    core (time_turns: the order turning each round) for at least `runs`
    rounds and SPAN seconds a side; each one's median new/old over the
    rounds with its 95% confidence interval (stats). Meant for a machine
    doing nothing else (aws-settle.yml). `new_env`: settings for building
    the side after (a switch compared with the same compiler on both
    sides). Writes bench/settle.md; 1 when a
    benchmark is slower beyond the interval, else 0."""
    new = Path(mimic_exe())
    if not old.exists():
        print(f"error: no mimic at {old}", file=sys.stderr)
        return 2
    cpu, _ = machine()
    what = f" (after: {' '.join(f'{k}={v}' for k, v in new_env.items())})" if new_env else ""
    lines = [f"## Wall time settling ({platform_id()}, {cpu}, one core){what}", "", f"Each benchmark timed in turns with the compiler before and after, at least {runs} rounds and {SPAN:g} s a side; the median of after/before over the rounds and its 95% confidence interval. Slower or faster: the median beyond ±{SETTLE_TIE * 100:g}% and the whole interval on that side; otherwise a tie.", "", "| Benchmark | Rounds | Before (median) | After (median) | After/before | 95% interval | |", "|---|---|---|---|---|---|---|"]
    rounds: dict = {}
    slower, faster = [], []
    for b in benches:
        if not (b / "main.mim").exists() or (b / "load").is_dir():
            lines.append(f"| {b.name} | | | | | | not settled here (no program, or a server) |")
            continue
        print(f"  {b.name}", flush=True)
        expected = (b / "expected.txt").read_text(encoding="utf-8").strip()
        src = b / "main.mim"
        try:
            exes = {"old": build_with(old, src, {}, "old"), "new": build_with(new, src, new_env or {}, "new")}
            for exe in exes.values():
                check_run(exe, ONE_CORE, expected)
        except RuntimeError as e:
            lines.append(f"| {b.name} | | | | | | {str(e).strip().splitlines()[0][:120]} |")
            continue
        got: list = []
        time_turns({k: (exe, ONE_CORE) for k, exe in exes.items()}, runs, rounds=got)
        rounds[b.name] = got
        per, _ = stats({b.name: got}, "new", "old")
        if b.name not in per:
            lines.append(f"| {b.name} | | | | | | no times |")
            continue
        n, med, lo, hi = per[b.name]
        t_old = median([r["old"] for r in got if "old" in r])
        t_new = median([r["new"] for r in got if "new" in r])
        if med > 1 + SETTLE_TIE and lo > 1:
            verdict = "**slower**"
            slower.append(b.name)
        elif med < 1 - SETTLE_TIE and hi < 1:
            verdict = "faster"
            faster.append(b.name)
        else:
            verdict = "tie"
        lines.append(f"| {b.name} | {n} | {t_old:.4f} s | {t_new:.4f} s | {(med - 1) * 100:+.2f}% | {(lo - 1) * 100:+.2f}% … {(hi - 1) * 100:+.2f}% | {verdict} |")
    lines.append("")
    lines.append(f"**Slower:** {', '.join(slower)}." if slower else "Nothing slower.")
    if faster:
        lines.append(f"Faster: {', '.join(faster)}.")
    (HERE / "settle.md").write_text("\n".join(lines) + "\n", encoding="utf-8")
    print("\n" + "\n".join(lines))
    return 1 if slower else 0


def noise(benches, runs: int, times: int) -> int:
    """The gate's own comparison with the same compiler on both sides,
    `times` times per benchmark: every difference is noise. Its widest
    move is what the gate must allow for on this machine
    (bench/noise/<platform>.json)."""
    me = Path(mimic_exe())
    path = HERE / "noise" / f"{platform_id()}.json"
    # what is already measured stays: CI measures a third of the benchmarks
    # on each machine (--shard), and each benchmark carries its own date
    try:
        out = json.loads(path.read_text(encoding="utf-8"))["benchmarks"]
    except (OSError, ValueError, KeyError):
        out = {}
    measured = []
    for b in benches:
        if not (b / "main.mim").exists():
            continue
        print(f"  {b.name}", flush=True)
        changes = {}
        for _ in range(times):
            for key, (t_old, t_new) in pair(b, me, me, runs, False).items():
                changes.setdefault(key, []).append(t_new / t_old)
        out[b.name] = {"date": time.strftime("%Y-%m-%d")}
        for key, rs in changes.items():
            out[b.name][key] = {"spread": round(max(abs(r - 1) for r in rs), 4), "ratios": [round(r, 4) for r in rs]}
        measured.append(b.name)
    cpu, _ = machine()
    path.parent.mkdir(exist_ok=True)
    path.write_text(json.dumps({"platform": platform_id(), "cpu": cpu, "cores": os.cpu_count(), "rounds": times, "runs": runs, "date": time.strftime("%Y-%m-%d"), "how": "the same compiler on both sides of the gate's comparison", "benchmarks": out}, indent=1) + "\n", encoding="utf-8")
    print(f"\n{'benchmark':<16} {'1 core':>8} {'all cores':>10}   (widest move, same compiler both sides)")
    for name, v in ((n, out[n]) for n in measured):
        cell = lambda k: f"{v[k]['spread'] * 100:.1f}%" if k in v else "—"
        print(f"{name:<16} {cell('mimic'):>8} {cell('mimic-all'):>10}")
    print(f"\nwritten to {path.relative_to(ROOT)}")
    return 0


def record(path: Path, cpu: str, runs: int, load: float, rows) -> None:
    """Append this run to the history; report Mimic times >10% slower than
    the last run on the same machine (same CPU and core count)."""
    try:
        commit = subprocess.run(["git", "rev-parse", "--short", "HEAD"], cwd=ROOT, capture_output=True, text=True).stdout.strip()
    except OSError:
        commit = ""
    entry = {
        "date": time.strftime("%Y-%m-%dT%H:%M:%S"),
        "commit": commit,
        "cpu": cpu,
        "os": f"{platform.system()} {platform.release()}",
        "cores": os.cpu_count(),
        "load": round(load, 1),
        "runs": runs,
        "results": {name: {k: round(v, 4) for k, v in t.items()} for name, t in rows},
    }
    last = None
    if path.exists():
        for line in path.read_text(encoding="utf-8").splitlines():
            try:
                e = json.loads(line)
            except ValueError:
                continue
            if e.get("cpu") == cpu and e.get("cores") == entry["cores"]:
                last = e
    if last:
        slower = []
        for name, t in entry["results"].items():
            old = last["results"].get(name, {})
            for k in ("mimic", "mimic-all"):
                if k in t and k in old and old[k] > 0 and t[k] > old[k] * 1.10:
                    slower.append(f"  {name} ({k}): {old[k]:.3f} s -> {t[k]:.3f} s (+{(t[k] / old[k] - 1) * 100:.0f}%)")
        print(f"\ncompared with {last['date']} ({last['commit']}):")
        print("\n".join(slower) if slower else "  no Mimic time is more than 10% slower")
    with path.open("a", encoding="utf-8") as f:
        f.write(json.dumps(entry) + "\n")


if __name__ == "__main__":
    sys.exit(main())

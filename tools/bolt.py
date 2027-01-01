#!/usr/bin/env python3
"""BOLT for the compiler: its machine code laid out again from a profile of
its own runs (hot code together, cold code split off), LLVM's included.
Linux x86-64 only (llvm-bolt reads ELF), and on a machine with more memory
than GitHub's runners: the compiler holds all of LLVM, and llvm-bolt ran out
of their 16 GB (2027-01-02).

    tools/bolt.py optimize MIMIC OUT    MIMIC (linked with --emit-relocs) → OUT
    tools/bolt.py train MIMIC           only the training runs
    tools/bolt.py wall A B [--reps N]   wall times of A and B, alternated

The training set is fixed: the corpus's programs (bench/*/main.mim, never
bench/heldout), each checked, built and built for debug, and a generated
program of 5,000 lines made of them, as tools/compile-time.py makes its own.
`wall` times other programs: the corpus's `regex` and a one-line program
built, and generated programs of 100k and 2k lines checked and built.
"""

import argparse
import glob
import os
import shutil
import statistics
import subprocess
import sys
import tempfile
import time
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(ROOT / "tools"))
import importlib  # noqa: E402

ct = importlib.import_module("compile-time")


def corpus():
    return [d / "main.mim" for d in sorted((ROOT / "bench").iterdir()) if d.name != "heldout" and (d / "main.mim").is_file()]


def train(mimic):
    work = Path(tempfile.mkdtemp(prefix="mimic-bolt-train-"))
    (work / "p5k.mim").write_text(ct.corpus_program(5_000))
    runs = [[a, str(f)] for a in ("check", "build") for f in corpus()]
    runs += [["build", "--debug", str(f)] for f in corpus()]
    runs += [["check", "p5k.mim"], ["build", "--debug", "p5k.mim"], ["build", "p5k.mim"]]
    env = dict(os.environ, MIMIC_HOME=str(work / "home"), NO_COLOR="1")
    t0, failed = time.time(), 0
    for args in runs:
        r = subprocess.run([str(mimic)] + args, cwd=work, env=env, capture_output=True, stdin=subprocess.DEVNULL)
        failed += r.returncode != 0
    print(f"training: {len(runs) - failed} of {len(runs)} runs, {time.time() - t0:.0f} s", flush=True)
    shutil.rmtree(work, ignore_errors=True)
    return failed <= len(runs) // 10


def optimize(mimic, out):
    bolt = shutil.which("llvm-bolt") or max(glob.glob("/usr/lib/llvm-*/bin/llvm-bolt"), default=None)
    if not bolt:
        sys.exit("no llvm-bolt")
    merge = str(Path(bolt).with_name("merge-fdata"))
    prof = Path(tempfile.mkdtemp(prefix="mimic-bolt-"))
    inst = prof / "mimic-inst"
    t0 = time.time()
    subprocess.run([bolt, mimic, "-instrument", "-o", str(inst), f"--instrumentation-file={prof}/prof", "--instrumentation-file-append-pid"], check=True)
    print(f"instrumented: {time.time() - t0:.0f} s", flush=True)
    if not train(inst):
        sys.exit("more than a tenth of the training runs failed")
    with open(prof / "all.fdata", "w") as f:
        subprocess.run([merge] + sorted(glob.glob(str(prof / "prof.*"))), stdout=f, check=True)
    t1 = time.time()
    subprocess.run([
        bolt, mimic, "-o", out, f"-data={prof}/all.fdata",
        "-reorder-blocks=ext-tsp", "-reorder-functions=cdsort", "-split-functions", "-split-all-cold", "-split-eh",
        "-icf=1", "-use-gnu-stack", "-dyno-stats",
    ], check=True)
    print(f"optimized: {time.time() - t1:.0f} s; BOLT in all {(time.time() - t0) / 60:.1f} minutes", flush=True)
    subprocess.run(["strip", out], check=True)
    shutil.rmtree(prof, ignore_errors=True)


def wall(a, b, reps):
    work = Path(tempfile.mkdtemp(prefix="mimic-bolt-wall-"))
    (work / "hello.mim").write_text(ct.HELLO)
    shutil.copy(ROOT / "bench" / "regex" / "main.mim", work / "regex.mim")
    (work / "p100k.mim").write_text(ct.corpus_program(100_000))
    (work / "p2k.mim").write_text(ct.corpus_program(2_000))
    cases = [
        ("check 100k lines", ["check", "p100k.mim"]),
        ("build regex", ["build", "regex.mim"]),
        ("build hello", ["build", "hello.mim"]),
        ("build --debug 2k lines", ["build", "--debug", "p2k.mim"]),
        ("build 2k lines", ["build", "p2k.mim"]),
    ]
    bins = {"A": a, "B": b}
    env = {k: dict(os.environ, MIMIC_HOME=str(work / f"home-{k}"), MIMIC_THREADS="1", MIMIC_CODEGEN_THREADS="1", NO_COLOR="1") for k in bins}
    for k, m in bins.items():
        for _, args in cases:
            subprocess.run([m] + args, cwd=work, env=env[k], capture_output=True, check=True)
    print(f"A = {a}\nB = {b}\n\nmedian of {reps} (one thread, alternated)\n")
    print("| case | A s | B s | B/A |\n|---|---:|---:|---:|")
    for label, args in cases:
        ts = {"A": [], "B": []}
        for i in range(reps):
            for k in ("A", "B") if i % 2 == 0 else ("B", "A"):
                # (a build from the sources: its output from the run before removed)
                for d in (work / f"home-{k}" / "cache" / "run").glob("*/*"):
                    shutil.rmtree(d, ignore_errors=True)
                t = time.perf_counter()
                subprocess.run([bins[k]] + args, cwd=work, env=env[k], capture_output=True, check=True)
                ts[k].append(time.perf_counter() - t)
        ma, mb = statistics.median(ts["A"]), statistics.median(ts["B"])
        print(f"| {label} | {ma:.3f} | {mb:.3f} | {mb / ma:.3f} |", flush=True)
    shutil.rmtree(work, ignore_errors=True)


if __name__ == "__main__":
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("cmd", choices=["optimize", "train", "wall"])
    ap.add_argument("args", nargs="+")
    ap.add_argument("--reps", type=int, default=11)
    a = ap.parse_args()
    if a.cmd == "optimize":
        optimize(os.path.abspath(a.args[0]), os.path.abspath(a.args[1]))
    elif a.cmd == "train":
        sys.exit(0 if train(os.path.abspath(a.args[0])) else 1)
    else:
        wall(os.path.abspath(a.args[0]), os.path.abspath(a.args[1]), a.reps)

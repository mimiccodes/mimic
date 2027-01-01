#!/usr/bin/env python3
"""How `mimic check` scales with the program and with the threads.

    tools/check-scaling.py MIMIC [--lines 10000 100000] [--threads 1 2 4 8] [--runs 3] [--env VAR=value ...]

Writes programs of about so many lines made of the corpus's programs (each
in a module of its own, the same program again under another name once they
run out, as `corpus_program` in crates/mimic-cli/tests/golden.rs makes them;
never bench/heldout) and checks each with `MIMIC_THREADS` set to each count:
the best wall time of the runs, and the speed-up over one thread. Extra
variables for the compiler can be given with --env.
"""
import argparse
import os
import subprocess
import sys
import tempfile
import time

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))


def corpus_program(lines):
    bench = os.path.join(ROOT, "bench")
    progs = []
    for name in sorted(os.listdir(bench)):
        path = os.path.join(bench, name, "main.mim")
        if name == "heldout" or not os.path.isfile(path):
            continue
        src = open(path, encoding="utf-8").read()
        if any(l.startswith(("use ", "extern ", "trusted ")) for l in src.split("\n")):
            continue
        body = src.split("\n", 1)[1] if "\n" in src else ""
        progs.append((name, body.replace("\nfn main()", "\npub fn main()")))
    out, n, k, mains = ["module main\n\n"], 2, 0, []
    while n < lines:
        name, body = progs[k % len(progs)]
        m = f"{name}_{k // len(progs)}"
        out.append(f"module {m} {{\n{body}\n}}\n")
        n += len(body.splitlines()) + 2
        mains.append(m)
        k += 1
    out.append("fn main() {\n" + "".join(f"    {m}::main()\n" for m in mains) + "}\n")
    return "".join(out)


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("mimic")
    ap.add_argument("--lines", type=int, nargs="+", default=[10000, 100000])
    ap.add_argument("--threads", type=int, nargs="+", default=[1, 2, 4, 8])
    ap.add_argument("--runs", type=int, default=5)
    ap.add_argument("--env", nargs="*", default=[], help="VAR=value for the compiler")
    a = ap.parse_args()
    extra = dict(e.split("=", 1) for e in a.env)
    print(f"`mimic check`, best of {a.runs} wall times; {os.cpu_count()} CPUs; {' '.join(a.env) or 'no extra variables'}\n")
    print("| lines | " + " | ".join(f"{t} thread{'s' if t > 1 else ''}" for t in a.threads) + " |")
    print("|---" * (len(a.threads) + 1) + "|")
    with tempfile.TemporaryDirectory() as d:
        for lines in a.lines:
            f = os.path.join(d, f"p{lines}.mim")
            with open(f, "w", encoding="utf-8") as fh:
                fh.write(corpus_program(lines))
            cells, one = [], None
            for t in a.threads:
                env = dict(os.environ, MIMIC_THREADS=str(t), **extra)
                best = float("inf")
                for _ in range(a.runs):
                    start = time.perf_counter()
                    r = subprocess.run([a.mimic, "check", f], env=env, stdin=subprocess.DEVNULL, capture_output=True, text=True)
                    best = min(best, time.perf_counter() - start)
                    if r.returncode != 0:
                        sys.exit(f"{lines} lines, {t} threads: {r.stderr}")
                one = one or best
                cells.append(f"{best:.2f} s" + ("" if t == a.threads[0] else f" ({one / best:.2f}×)"))
            print(f"| {lines:,} | " + " | ".join(cells) + " |", flush=True)


if __name__ == "__main__":
    main()

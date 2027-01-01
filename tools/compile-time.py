#!/usr/bin/env python3
"""The compiler's own speed, phase by phase: two compilers (the one a pull
request changes and the one it makes) compile the same programs under
valgrind's callgrind, which counts the instructions each phase runs, and a
phase of the new one that takes more than 10% more instructions than the old
one's fails the check.

    tools/compile-time.py --old BASE/mimic --new target/release/mimic

Instructions, not seconds: a shared CI machine's wall time varies by more
than the 10% this looks for, a count of instructions by well under 1%. Each
`--timings` mark of the compiler asks callgrind to write its counts so far
(crates/mimic-syntax/src/timings.rs), so one run gives every phase. A
compiler without `--timings` (one from before it) is compared by its whole
run only.

The programs: a one-line program (debug and release builds), the corpus's
`regex` (a release build, `mimic build`'s default), and a generated program of 10,000 lines made of
the corpus's programs, each in a module of its own, as the compile-time
scaling test makes it (checked), and one of 2,000 (built for debug). The
debug builds are counted twice: with the cache of machine code per
function as the warm-up left it (every part there), and with it empty. The
runs go at once, one per core. One thread
(`MIMIC_THREADS=1`), each compiler with a cache of its own warmed first (the
prelude's parse, the runtime), and the build's output removed before each
counted run, so what is counted is a whole build from the sources.

Phases of fewer than --floor instructions (default 2 million) or under 2% of
their run are shown but never fail it: a phase that small moves by more than
10% with nothing changed in it (where a hash table's buckets fall).

Prints a table (Markdown, also written to --out) and exits 1 on a rise.
"""

import argparse
import concurrent.futures
import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent

HELLO = 'module main\n\nfn main() {\n    print("hello")\n}\n'


def corpus_program(lines):
    """The generated program of crates/mimic-cli/tests/golden.rs (corpus_program)."""
    bench = ROOT / "bench"
    progs = []
    for d in sorted(bench.iterdir()):
        f = d / "main.mim"
        if not f.is_file() or d.name == "heldout":
            continue
        src = f.read_text()
        # (the held-out programs are never used; programs naming other modules or C cannot be moved)
        if any(l.startswith(("use ", "extern ", "trusted ")) for l in src.split("\n")):
            continue
        body = src.split("\n", 1)[1] if "\n" in src else ""
        progs.append((d.name, body.replace("\nfn main()", "\npub fn main()")))
    out = ["module main\n\n"]
    n, k, mains = 2, 0, []
    while n < lines:
        name, body = progs[k % len(progs)]
        m = f"{name}_{k // len(progs)}"
        out.append(f"module {m} {{\n{body}\n}}\n")
        n += len(body.splitlines()) + 2
        mains.append(m)
        k += 1
    out.append("fn main() {\n")
    out += [f"    {m}::main()\n" for m in mains]
    out.append("}\n")
    return "".join(out)


def cases(work):
    (work / "hello.mim").write_text(HELLO)
    shutil.copy(ROOT / "bench" / "regex" / "main.mim", work / "regex.mim")
    (work / "p10k.mim").write_text(corpus_program(10_000))
    (work / "p2k.mim").write_text(corpus_program(2_000))
    return [
        ("hello, build --debug", ["build", "--debug", "hello.mim"]),
        ("hello, build", ["build", "hello.mim"]),
        ("regex, build", ["build", "regex.mim"]),
        ("10k lines, check", ["check", "p10k.mim"]),
        ("2k lines, build --debug", ["build", "--debug", "p2k.mim"]),
        # (the same debug builds with the cache of machine code per function
        # empty: the runs above find every part there, from the warm-up)
        ("hello, build --debug, cold objects", ["build", "--debug", "hello.mim"]),
        ("2k lines, build --debug, cold objects", ["build", "--debug", "p2k.mim"]),
    ]


COLD = "cold objects"


def has_timings(mimic):
    out = subprocess.run([mimic, "build", "--help"], capture_output=True, text=True)
    return "--timings" in out.stdout


def env_for(home):
    env = dict(os.environ)
    env.update(MIMIC_HOME=str(home), MIMIC_THREADS="1", MIMIC_CODEGEN_THREADS="1", NO_COLOR="1")
    return env


def count(mimic, args, work, home, timed, tag):
    """One run under callgrind: [(phase, level, instructions)], the last
    entry the time after the last mark ("exit"), phases by their own names
    and levels when the compiler has `--timings`."""
    # (the build made at the warm-up goes, or it would be reused)
    stem, profile = Path(args[-1]).stem, "debug" if "--debug" in args else "release"
    for d in (home / "cache" / "run").glob(f"{stem}-*/{profile}"):
        shutil.rmtree(d, ignore_errors=True)
    cg = work / f"cg-{tag}"
    shutil.rmtree(cg, ignore_errors=True)
    cg.mkdir()
    cmd = [
        "valgrind", "--tool=callgrind", f"--callgrind-out-file={cg}/out.%p",
        "--dump-line=no", "--compress-strings=no", "--compress-pos=no",
    ]
    argv = [args[0]] + (["--timings=json"] if timed else []) + args[1:]
    r = subprocess.run(cmd + [mimic] + argv, cwd=work, env=env_for(home), capture_output=True, text=True)
    if r.returncode != 0:
        sys.exit(f"{mimic} {' '.join(argv)} failed under valgrind:\n{r.stderr[-3000:]}")
    levels = []
    for line in r.stderr.splitlines():
        if line.startswith('{"timings"'):
            levels = [(p["phase"], p["level"]) for p in json.loads(line)["timings"]["phases"]]
    parts = []
    for f in cg.iterdir():
        text = f.read_text(errors="replace")
        part = re.search(r"^part:\s*(\d+)", text, re.M)
        trig = re.search(r"^desc: Trigger: (.*)$", text, re.M)
        tot = re.search(r"^(?:summary|totals):\s*(\d+)", text, re.M)
        parts.append((int(part.group(1)) if part else 1 << 30, trig.group(1) if trig else "", int(tot.group(1)) if tot else 0))
    parts.sort()
    rows = []
    for i, (_, trig, n) in enumerate(parts):
        if i < len(levels):
            name, level = levels[i]
            if name not in trig:
                sys.exit(f"callgrind's dump {i + 1} ({trig}) is not the phase `{name}`")
            rows.append((name, level, n))
        else:
            rows.append(("exit" if levels else "whole run", 0, n))
    if levels and len(parts) != len(levels) + 1:
        sys.exit(f"{len(parts)} dumps from callgrind for {len(levels)} phases")
    return rows


def inclusive(rows):
    """Level-0 phases with the level-1 steps before each (code generation's)
    added to it, in order; the steps also on their own, under it."""
    out, pending = [], []
    for name, level, n in rows:
        if level > 0:
            pending.append((name, n))
            continue
        out.append((name, n + sum(p for _, p in pending), False))
        out += [(p, pn, True) for p, pn in pending]
        pending = []
    out += [(p, pn, True) for p, pn in pending]
    return out


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--old", required=True, help="the compiler before the change")
    ap.add_argument("--new", required=True, help="the compiler after it")
    ap.add_argument("--limit", type=float, default=10.0, help="the rise that fails, in percent (10)")
    ap.add_argument("--floor", type=float, default=2e6, help="phases under this many instructions never fail (2e6)")
    ap.add_argument("--out", help="also write the table here (Markdown)")
    a = ap.parse_args()
    if not shutil.which("valgrind"):
        sys.exit("valgrind is needed (it counts the instructions)")
    old, new = os.path.abspath(a.old), os.path.abspath(a.new)
    work = Path(tempfile.mkdtemp(prefix="mimic-compile-time-"))
    timed = {old: has_timings(old), new: has_timings(new)}
    homes = {old: work / "home-old", new: work / "home-new"}
    todo = cases(work)
    # caches warmed (prelude, runtime), uncounted
    for c in (old, new):
        for _, args in todo:
            r = subprocess.run([c] + args, cwd=work, env=env_for(homes[c]), capture_output=True, text=True)
            if r.returncode != 0:
                sys.exit(f"{c} {' '.join(args)} failed:\n{r.stderr[-3000:]}")
    # a run with the machine code cache empty: a copy of the warmed cache
    # of its own without it (the other runs share theirs)
    def home(c, i):
        if COLD not in todo[i][0]:
            return homes[c]
        h = work / f"home-{'old' if c == old else 'new'}{i}"
        shutil.copytree(homes[c], h, ignore=lambda d, names: ["objects"] if Path(d).name == "cache" else [], symlinks=True)
        return h
    # every run at once, as many as the machine has cores (valgrind runs a
    # program on one; each compiler has its cache, each program its output)
    jobs = [(c, i) for i in range(len(todo)) for c in (old, new)]
    run_homes = {(c, i): home(c, i) for c, i in jobs}
    with concurrent.futures.ThreadPoolExecutor(max(1, os.cpu_count() or 1)) as pool:
        futs = {(c, i): pool.submit(count, c, todo[i][1], work, run_homes[(c, i)], timed[c], f"{'old' if c == old else 'new'}{i}") for c, i in jobs}
        counted = {k: f.result() for k, f in futs.items()}
    lines = [f"## Compile time (instructions, {'per phase' if all(timed.values()) else 'whole runs: the old compiler has no --timings'})", ""]
    lines += ["| run | phase | before | after | change |", "|---|---|---:|---:|---:|"]
    failed = []
    for i, (label, _) in enumerate(todo):
        o, n = counted[(old, i)], counted[(new, i)]
        oi, ni = inclusive(o), inclusive(n)
        ot, nt = sum(r[2] for r in o), sum(r[2] for r in n)
        if [r[0] for r in oi] != [r[0] for r in ni]:
            # (phases added or renamed, or none before: the whole run
            # judged, the new compiler's phases shown)
            for name, nv, sub in ni if len(ni) > 1 else []:
                shown = f"&nbsp;&nbsp;{name}" if sub else name
                lines.append(f"| {label} | {shown} | | {nv / 1e6:.2f} M | |")
            oi, ni = [], []
        for (name, ov, sub), (_, nv, _) in zip(oi, ni):
            if name == "whole run":
                continue
            ch = (nv / ov - 1) * 100 if ov else 0.0
            # (not what runs after the last phase: freeing, on another thread, races the exit)
            gated = ov >= a.floor and ov >= 0.02 * ot and name != "exit"
            bad = gated and ch > a.limit
            if bad:
                failed.append(f"{label}: {name} {ch:+.1f}%")
            shown = f"&nbsp;&nbsp;{name}" if sub else name
            lines.append(f"| {label} | {shown} | {ov / 1e6:.2f} M | {nv / 1e6:.2f} M | {ch:+.1f}%{' **over**' if bad else ('' if gated else ' (small)')} |")
        ch = (nt / ot - 1) * 100 if ot else 0.0
        bad = ch > a.limit
        if bad:
            failed.append(f"{label}: total {ch:+.1f}%")
        lines.append(f"| {label} | **total** | {ot / 1e6:.2f} M | {nt / 1e6:.2f} M | {ch:+.1f}%{' **over**' if bad else ''} |")
        print(lines[-1], flush=True)
    lines.append("")
    lines.append(f"A phase over {a.limit:g}% more instructions fails (phases under {a.floor / 1e6:g} M instructions or 2% of their run are shown, not judged).")
    if failed:
        lines.append("")
        lines.append("**Over the limit:** " + "; ".join(failed))
    text = "\n".join(lines) + "\n"
    print(text)
    if a.out:
        Path(a.out).write_text(text)
    shutil.rmtree(work, ignore_errors=True)
    sys.exit(1 if failed else 0)


if __name__ == "__main__":
    main()

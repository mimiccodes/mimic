#!/usr/bin/env python3
"""Run prebuilt golden-fixture programs and compare their output with the
expected `.out` files: for targets whose programs are built on one machine
and run on another (Windows programs cross-built on Linux, for example).

    tools/build-fixtures.sh TARGET DIR   # on the building machine
    tools/run-fixtures.sh DIR            # on the target machine (runs this)

DIR holds <name>.out and <profile>/<name><suffix> for profile debug and
release. Every program runs like in the golden tests: debug, release,
debug on 8 threads one element per chunk (leak check on), release on one
thread with the GPU forced on. Programs run one per core at a time (the
runs of one program in order); those whose source depends on time,
threads or the network (as in golden.rs's run_fixtures) run one at a time
after the others. MIMIC_FIXTURE_JOBS sets how many run at once.
"""
import os
import shutil
import subprocess
import sys
import tempfile
import threading
from concurrent.futures import ThreadPoolExecutor

RUNS = [("debug", {}), ("release", {}), ("debug", {"MIMIC_THREADS": "8", "MIMIC_PAR_GRAIN": "1"}), ("release", {"MIMIC_THREADS": "1", "MIMIC_GPU": "always"})]
ALONE = ["time::clock", "time::sleep", "time::now", "usleep", "thread", "tcp::", "udp::", "http::", "ws::", "tls::", "listen("]
SOURCES = os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "tests", "fixtures", "run")
lock = threading.Lock()


def runs_alone(name):
    try:
        src = open(os.path.join(SOURCES, name + ".mim"), encoding="utf-8", errors="replace").read()
    except OSError:
        return False
    return any(w in src for w in ALONE)


def run_one(d, name):
    """The failures of one program's runs, as (count, report)."""
    want = open(os.path.join(d, name + ".out"), "rb").read()
    fails, report = 0, []
    for profile, envs in RUNS:
        label = f"{name} ({profile}{', ' + ' '.join(f'{k}={v}' for k, v in envs.items()) if envs else ''})"
        exe = next((e for e in (os.path.join(d, profile, name), os.path.join(d, profile, name + ".exe")) if os.path.isfile(e)), None)
        if exe is None:
            fails += 1
            report.append(f"FAIL {name} ({profile}): not built")
            continue
        # each run in a temporary directory of its own, as its TMPDIR too
        tmp = tempfile.mkdtemp()
        env = dict(os.environ, TMPDIR=tmp, TMP=tmp, TEMP=tmp, **envs)
        try:
            # (a program that hangs fails on its own instead of stopping the run)
            p = subprocess.run([exe], cwd=tmp, env=env, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.PIPE, timeout=120)
            out, err, code = p.stdout, p.stderr, p.returncode
        except subprocess.TimeoutExpired as e:
            out, err, code = e.stdout or b"", (e.stderr or b"") + b"\n(stopped after 120 s)", 124
        finally:
            shutil.rmtree(tmp, ignore_errors=True)
        if out != want or code != 0 or b"leak" in err:
            fails += 1
            lines = [f"FAIL {label}: exit {code}"]
            if out != want:
                lines.append("--- want\n" + want[:2000].decode(errors="replace") + "--- got\n" + out[:2000].decode(errors="replace"))
            lines.append(err[:2000].decode(errors="replace"))
            report.append("\n".join(lines))
    return fails, "\n".join(report)


def main():
    d = os.path.abspath(sys.argv[1])
    names = sorted(f[: -len(".out")] for f in os.listdir(d) if f.endswith(".out"))
    jobs = int(os.environ.get("MIMIC_FIXTURE_JOBS") or 0) or os.cpu_count() or 1
    solo = [n for n in names if runs_alone(n)]
    pooled = [n for n in names if n not in solo]
    fail = 0

    def one(name):
        nonlocal fail
        f, report = run_one(d, name)
        with lock:
            fail += f
            if report:
                print(report, flush=True)

    with ThreadPoolExecutor(max_workers=jobs) as pool:
        list(pool.map(one, pooled))
    for name in solo:
        one(name)
    total = len(names) * len(RUNS)
    print(f"{total - fail} of {total} runs passed ({len(pooled)} programs {jobs} at a time, {len(solo)} alone)")
    sys.exit(1 if fail else 0)


if __name__ == "__main__":
    main()

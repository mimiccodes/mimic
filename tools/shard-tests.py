#!/usr/bin/env python3
"""Run one shard of a libtest executable's tests (CI splits the golden tests
across jobs; the executable is built once, by the build job).

    tools/shard-tests.py EXE K N [libtest arguments]

The tests that go through the fixtures (SPLIT) run in every shard with
MIMIC_SHARD=K/N in the environment, each over its own share of the fixtures;
every other test runs in the one shard its place in the sorted list gives it
(the slow ones listed in HEAVY first, so they land in different shards).
The tests in ALONE (their verdict depends on time or load) run first, one at a time, with
nothing else running. Exit status 0 when every test of the shard passed.
"""
import os
import subprocess
import sys

SPLIT = ["fail_fixtures", "net_fixtures", "run_fixtures"]
# the long-running tests, spread over the shards before the rest
# the tests whose verdict depends on time or load: alone, before the others
ALONE = ["check_time_grows_linearly", "websocket_scale"]
HEAVY = ["wasi_fixtures", "websocket_scale", "every_backend_compiles", "language_server", "c_import_sqlite", "abi_conformance", "http_keep_alive", "web_pages"]


def main():
    exe, k, n = sys.argv[1], int(sys.argv[2]), int(sys.argv[3])
    extra = sys.argv[4:]
    out = subprocess.run([exe, "--list", "--format", "terse"], check=True, capture_output=True, text=True).stdout
    names = sorted(l[: -len(": test")] for l in out.splitlines() if l.endswith(": test"))
    others = [t for t in names if t not in SPLIT]
    heavy = [t for t in HEAVY if t in others]
    ordered = heavy + [t for t in others if t not in heavy]
    mine = [t for i, t in enumerate(ordered) if i % n == k]
    mine += [t for t in SPLIT if t in names]
    print(f"shard {k}/{n}: {len(mine)} tests: {' '.join(mine)}", flush=True)
    env = dict(os.environ, MIMIC_SHARD=f"{k}/{n}")
    solo = [t for t in mine if t in ALONE]
    rest = [t for t in mine if t not in ALONE]
    status = 0
    if solo:
        status |= subprocess.run([exe, "--exact", "--test-threads=1", *solo, *extra], env=env).returncode
    status |= subprocess.run([exe, "--exact", *rest, *extra], env=env).returncode
    sys.exit(1 if status else 0)


if __name__ == "__main__":
    main()

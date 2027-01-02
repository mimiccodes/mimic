#!/usr/bin/env python3
"""Every frame of a profile of the corpus named.

Profiles each corpus program (bench/<name>/main.mim; never the held-out
set) with `mimic profile --json` and fails when a sampled frame has no name:
the `unnamed` list of the report (a compiler-made function not named after
its owner, `_mimic_lambda_3`, or an address with no symbol at all, `?`).

    tools/profile-names.py [--mimic PATH] [name ...]
"""

import argparse
import json
import os
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent


def main() -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("--mimic", default=str(ROOT / "target" / "release" / "mimic"))
    ap.add_argument("names", nargs="*")
    a = ap.parse_args()
    names = a.names or sorted(d.name for d in (ROOT / "bench").iterdir() if (d / "main.mim").is_file() and d.name != "heldout")
    bad, failed, seen = [], [], 0
    for n in names:
        f = ROOT / "bench" / n / "main.mim"
        # (a program still running after a minute is profiled up to there)
        r = subprocess.run([a.mimic, "profile", "--json", "--for", "60", str(f)], capture_output=True, text=True, encoding="utf-8", errors="replace", stdin=subprocess.DEVNULL, env=dict(os.environ, MIMIC_THREADS="2"))
        try:
            v = json.loads(r.stdout)
        except json.JSONDecodeError:
            failed.append(f"{n}: no report (status {r.returncode})\n{r.stderr[-2000:]}")
            continue
        seen += v.get("samples", 0)
        names_here = v.get("unnamed", [])
        parts = [f"{x['function']}::{x['part']}" if x.get("part") else x["function"] for x in v.get("functions", [])]
        print(f"{n:<16} {v.get('samples', 0):>6} samples  top: {', '.join(parts[:3])}", flush=True)
        if names_here:
            bad.append(f"{n}: unnamed frames {names_here}")
    print(f"\n{len(names)} programs, {seen} samples")
    for x in failed:
        print(f"could not profile {x}")
    for x in bad:
        print(x)
    return 1 if bad or failed else 0


if __name__ == "__main__":
    sys.exit(main())

#!/usr/bin/env python3
"""The size of every benchmark's release executable (and of hello world).

Builds each benchmark in bench/ with --release and prints its executable's
size in bytes and its machine code's (`llvm-size`, when on the PATH),
sorted, with the total and the median, and the sections of hello world and
of the median program: how the binaries Mimic makes are kept small
(docs/gaps.md, binary size).

    python3 tools/sizes.py --mimic target/release/mimic [--out sizes.tsv] [names…]
"""

import argparse
import json
import os
import statistics
import subprocess
import sys
import tempfile
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent


PATHS: dict[str, str] = {}


def size(mimic: str, src: Path, name: str) -> int | None:
    r = subprocess.run([mimic, "build", "--release", str(src), "--emit-json"], capture_output=True, text=True)
    try:
        exe = json.loads(r.stdout)["artifacts"][0]["path"]
        PATHS[name] = exe
        return os.path.getsize(exe)
    except (ValueError, KeyError, IndexError, OSError):
        return None


def sections(exe: str) -> list[tuple[str, int]]:
    """The executable's sections and their sizes (llvm-size -A); none when
    llvm-size is not on the PATH."""
    try:
        out = subprocess.run(["llvm-size", "-A", exe], capture_output=True, text=True).stdout
    except OSError:
        return []
    rows = []
    for line in out.splitlines()[2:]:
        f = line.split()
        if len(f) >= 2 and f[1].isdigit() and f[0] != "Total":
            rows.append((f[0], int(f[1])))
    return rows


def symbols(exe: str) -> list[tuple[str, str, int]]:
    """The executable's symbols with a size (name, kind, bytes), largest
    first (`nm -S`, ELF only); none when nm is not on the PATH."""
    try:
        out = subprocess.run(["nm", "-S", "--size-sort", "-r", exe], capture_output=True, text=True).stdout
    except OSError:
        return []
    rows = []
    for line in out.splitlines():
        f = line.split()
        if len(f) == 4:
            try:
                rows.append((f[3], f[2], int(f[1], 16)))
            except ValueError:
                pass
    return rows


def code(exe: str | None) -> int | None:
    if not exe:
        return None
    s = sections(exe)
    return sum(n for name, n in s if name in (".text", "__text", "__stubs", ".init", ".fini", ".plt")) if s else None


def main() -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("--mimic", required=True)
    ap.add_argument("--out")
    ap.add_argument("names", nargs="*")
    a = ap.parse_args()
    names = a.names or sorted(p.name for p in (ROOT / "bench").iterdir() if (p / "main.mim").exists())
    rows = []
    with tempfile.TemporaryDirectory() as d:
        hello = Path(d) / "hello.mim"
        hello.write_text('module main\nfn main() { print("hello") }\n')
        rows.append(("(hello world)", size(a.mimic, hello, "(hello world)")))
        for n in names:
            rows.append((n, size(a.mimic, ROOT / "bench" / n / "main.mim", n)))
        ok = [s for _, s in rows if s is not None]
        rows.sort(key=lambda r: -(r[1] or 0))
        codes = {n: code(PATHS.get(n)) for n, _ in rows}
        lines = [f"{n}\t{s if s is not None else 'build failed'}\t{codes[n] if codes[n] is not None else ''}" for n, s in rows]
        okc = [c for c in codes.values() if c is not None]
        summary = f"TOTAL\t{sum(ok)}\t{sum(okc)}\nMEDIAN\t{int(statistics.median(ok)) if ok else 0}\t{int(statistics.median(okc)) if okc else ''}"
        print("\n".join(lines + [summary]))
        # (where the bytes are: hello world's sections and the median program's)
        built = sorted((s, n) for n, s in rows if s is not None and n != "(hello world)")
        for n in ["(hello world)"] + ([built[len(built) // 2][1]] if built else []):
            if n in PATHS:
                print(f"\nsections of {n}:")
                for sec, b in sections(PATHS[n]):
                    print(f"  {sec}\t{b}")
                big = symbols(PATHS[n])[:25]
                if big:
                    print(f"largest symbols of {n}:")
                    for sym, kind, b in big:
                        print(f"  {sym}\t{kind}\t{b}")
    if a.out:
        Path(a.out).write_text("name\tbytes\tcode\n" + "\n".join(lines + [summary]) + "\n")
    return 0


if __name__ == "__main__":
    sys.exit(main())

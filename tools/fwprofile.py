"""fenwick's update loop under the hardware counters (aws-profile.yml).

On Zen 4 and Zen 5, C's own fenwick update loop gets faster when each step
does extra, unrelated work; on Zen 3 and Intel it gets slower. This builds
variants of that loop (and bench/fenwick in C and Mimic), times each, and
counts with `perf stat` what the core does: cycles, instructions, branch
misses, store-to-load forwarding (hits and failures), pipeline restarts
(resyncs, e.g. memory-ordering clears), dispatch stalls on the load and
store queues, and the top-level split of dispatch slots.

    python3 tools/fwprofile.py --mimic ~/.mimic/bin/mimic --out profile

Writes <out>/summary.md (the table) and the raw perf output next to it.
Needs perf allowed to count (kernel.perf_event_paranoid <= 1). The AMD
events are given by their raw codes (Zen 5, family 0x1a), so they work even
when perf's own event list does not know this CPU.
"""
import argparse
import json
import os
import re
import subprocess
import sys
import time
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
SIZE = 1048576

HEAD = r'''// fenwick update phase, variant %(name)s: %(desc)s
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#define SIZE 1048576
static int64_t mix(int64_t v) {
    uint64_t x = (uint64_t)(v + 1) * 0x9E3779B97F4A7C15ull;
    x = (x ^ x >> 30) * 0xBF58476D1CE4E5B9ull;
    x = (x ^ x >> 27) * 0x94D049BB133111EBull;
    return (int64_t)((x ^ x >> 31) >> 1);
}
__attribute__((noinline, cold)) static void bad(void) { puts("bad"); exit(1); }
int main(void) {
    // a header like a list's (count, kind and rank, length, spare) then the elements
    int64_t *buf = calloc(SIZE + 1 + 4, sizeof(int64_t));
    buf[0] = 1; buf[1] = 1 | (1ll << 32); buf[2] = SIZE + 1;
    int64_t *volatile hp = buf;
    int64_t *h = hp;
    int64_t *t = h + 4;
    int64_t sink = 0;
    int64_t *ts[4] = { t, calloc(SIZE + 1, 8), calloc(SIZE + 1, 8), calloc(SIZE + 1, 8) };
    for (int64_t k = 0; k < 1000000; k++) {
        int64_t *u = ts[k & %(trees)s];
        (void)u;
        int64_t d = 1 + mix(2 * k + 1) %% 1000;
        for (int64_t i = 1 + mix(2 * k) %% SIZE; i <= SIZE; i += i & -i) {
%(body)s
        }
    }
    int64_t s = 0;
    for (int64_t i = 0; i <= SIZE; i++) s += t[i] * (i & 15);
    printf("%%lld %%lld\n", (long long)s, (long long)(sink & 1));
    free(buf);
    return 0;
}
'''

# name: (what it is, the loop body, extra flags, trees taken in turns)
VARIANTS = {
    "fwa": ("tight: a load, an add, a store", "t[i] += d;", [], 0),
    "fwb": ("count, kind and length read and checked at every node (the loop before #258)",
            "if (h[0] != 1 || h[1] != (1 | (1ll << 32)) || (uint64_t)i >= (uint64_t)h[2]) bad();\n            t[i] += d;", [], 0),
    "fwc": ("length read and checked at every node", "if ((uint64_t)i >= (uint64_t)h[2]) bad();\n            t[i] += d;", [], 0),
    "fwd": ("count read and checked at every node", "if (h[0] != 1) bad();\n            t[i] += d;", [], 0),
    "fwe": ("count, kind and length read at every node, no branch", "sink += h[0] ^ h[1] ^ h[2];\n            t[i] += d;", [], 0),
    "fwf": ("tight, with a compiler barrier", '__asm__ volatile("" ::: "memory");\n            t[i] += d;', [], 0),
    "fwg": ("tight, two nodes per step (unrolled by hand)", "t[i] += d; i += i & -i; if (i > SIZE) break;\n            t[i] += d;", [], 0),
    "fwh": ("tight, the load and store through volatile", "*(volatile int64_t *)&t[i] = *(volatile int64_t *)&t[i] + d;", [], 0),
    "fwi": ("tight, the next node prefetched for writing", "__builtin_prefetch(&t[i + (i & -i)], 1);\n            t[i] += d;", [], 0),
    "fwj": ("tight, loops aligned to 64 bytes", "t[i] += d;", ["-falign-loops=64"], 0),
    "fwk": ("tight, loops aligned to 32 bytes", "t[i] += d;", ["-falign-loops=32"], 0),
    "fwl": ("one extra load of the length, no branch", "sink += h[2];\n            t[i] += d;", [], 0),
    "fwm": ("tight, two trees taken in turns (consecutive updates share no node)", "u[i] += d;", [], 1),
    "fwn": ("tight, four trees taken in turns", "u[i] += d;", [], 3),
    "fwo": ("tight, three nops a node", '__asm__ volatile("nop\\n\\tnop\\n\\tnop");\n            t[i] += d;', [], 0),
    "fwp": ("tight, a chain of three additions a node (no memory)", "sink = (sink ^ i) + (sink >> 3) + 7;\n            t[i] += d;", [], 0),
    "fwq": ("two loads of the header into a sum (one dependent)", "sink += h[(sink & 0) + 2] + h[0];\n            t[i] += d;", [], 0),
}

# Zen 5 (family 0x1a) core events by raw code, from the processor's
# programming reference (perf's amdzen5 list); at most 6 to a group so
# nothing is multiplexed
ZEN5 = {
    "ls_stlf": "event=0x35",
    "ls_bad_status2.stli_other": "event=0x24,umask=0x02",
    "bp_redirects.resync": "event=0x9f,umask=0x01",
    "de_no_dispatch_per_slot.backend_stalls": "event=0x1a0,umask=0x1e",
    "de_no_dispatch_per_slot.no_ops_from_frontend": "event=0x1a0,umask=0x01",
    "de_src_op_disp.all": "event=0xaa,umask=0x07",
    "ex_ret_ops": "event=0xc1",
    "ex_no_retire.load_not_complete": "event=0xd6,umask=0xa2",
    "ex_no_retire.not_complete": "event=0xd6,umask=0x02",
    "de_dispatch_stall_cycle_dynamic_tokens_part1.load_queue_rsrc_stall": "event=0xae,umask=0x02",
    "de_dispatch_stall_cycle_dynamic_tokens_part1.store_queue_rsrc_stall": "event=0xae,umask=0x04",
    "de_dispatch_stall_cycle_dynamic_tokens_part2.ex_flush_recovery": "event=0xaf,umask=0x04",
    "de_dispatch_stall_cycle_dynamic_tokens_part2.retq": "event=0xaf,umask=0x20",
    "ls_dispatch.ld_dispatch": "event=0x29,umask=0x01",
    "ls_dispatch.store_dispatch": "event=0x29,umask=0x02",
    "ls_dispatch.ld_st_dispatch": "event=0x29,umask=0x04",
    "ls_dmnd_fills_from_sys.all": "event=0x43,umask=0xff",
    "ls_l1_d_tlb_miss.all": "event=0x45,umask=0xff",
    "ls_l1_d_tlb_miss.all_l2_miss": "event=0x45,umask=0xf0",
    "ls_mab_alloc.load_store_allocations": "event=0x41,umask=0x07",
    "ls_misal_loads.ma64": "event=0x47,umask=0x01",
}
GENERIC = ["cycles", "instructions", "branch-misses"]
# in the order they matter most (the first ones fill the first groups)
WANTED = GENERIC + [
    "ls_stlf", "ls_bad_status2.stli_other", "bp_redirects.resync",
    "de_dispatch_stall_cycle_dynamic_tokens_part1.load_queue_rsrc_stall",
    "de_dispatch_stall_cycle_dynamic_tokens_part1.store_queue_rsrc_stall",
    "de_dispatch_stall_cycle_dynamic_tokens_part2.ex_flush_recovery",
    "de_dispatch_stall_cycle_dynamic_tokens_part2.retq",
    "de_no_dispatch_per_slot.backend_stalls", "de_no_dispatch_per_slot.no_ops_from_frontend",
    "de_src_op_disp.all", "ex_ret_ops", "ex_no_retire.load_not_complete", "ex_no_retire.not_complete",
    "ls_dispatch.ld_dispatch", "ls_dispatch.store_dispatch", "ls_dispatch.ld_st_dispatch",
    "ls_dmnd_fills_from_sys.all", "ls_l1_d_tlb_miss.all", "ls_l1_d_tlb_miss.all_l2_miss",
    "ls_mab_alloc.load_store_allocations", "ls_misal_loads.ma64",
]
# a group: cycles and instructions and two more, four counters in all (a
# virtual machine may give fewer than the six Zen 5 has)
PER_GROUP = 2


def sh(cmd, **kw):
    try:
        return subprocess.run(cmd, capture_output=True, text=True, **kw)
    except OSError as e:  # the tool itself is missing
        return subprocess.CompletedProcess(cmd, 127, "", f"{cmd[0]}: {e}")


def failed(name, output):
    # loud: an error annotation on the run, and the compiler's words
    print(f"::error::{name}: build failed", flush=True)
    print(output, flush=True)


def zen5():
    info = sh(["lscpu"]).stdout
    fam = re.search(r"^CPU family:\s*(\d+)", info, re.M)
    return "AuthenticAMD" in info and fam is not None and int(fam.group(1)) == 26


def spec(name):
    return f"cpu/{ZEN5[name]},name={name}/" if name in ZEN5 else name


def parse(stderr, log):
    """perf stat -x , output: event -> count (missing when not counted)"""
    counts = {}
    for line in stderr.splitlines():
        f = line.split(",")
        if len(f) < 3:
            continue
        try:
            counts[f[2]] = float(f[0])
        except ValueError:
            if log:
                log.write(f"(no count: {line})\n")
    return counts


def usable(events):
    """the events perf counts here, each tried alone; and the others, with why"""
    ok, dropped = [], {}
    for e in events:
        r = sh(["perf", "stat", "-x", ",", "-e", spec(e), "--", "true"])
        if e in parse(r.stderr, None):
            ok.append(e)
        else:
            line = next((ln for ln in r.stderr.splitlines() if "<not" in ln), r.stderr.strip()[-200:])
            m = re.search(r"<not [a-z]+>", line)
            dropped[e] = m.group(0) if m else (line or "no output")
    return ok, dropped


def perf_stat(exe, events, pin, reps, log, grouped=True):
    ev = ",".join(spec(e) for e in events)
    cmd = ["perf", "stat", "-x", ",", "-r", str(reps), "-e", "{" + ev + "}" if grouped else ev,
           "--", *pin, str(exe)]
    r = sh(cmd)
    log.write(f"$ {' '.join(cmd)}\n{r.stderr}\n")
    return parse(r.stderr, log)


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--mimic", required=True, help="the mimic executable (builds Mimic's fenwick, natively)")
    ap.add_argument("--cc", default=os.environ.get("CC", "cc"), help="the C compiler (default: $CC or cc, the system's)")
    ap.add_argument("--out", default="profile")
    ap.add_argument("--cpu", default="2", help="the core every run is pinned to")
    ap.add_argument("--reps", type=int, default=3, help="perf stat runs per group (averaged)")
    ap.add_argument("--times", type=int, default=5, help="timed runs per program (best of)")
    a = ap.parse_args()
    out = Path(a.out).resolve()
    src = out / "src"
    bins = out / "bin"
    src.mkdir(parents=True, exist_ok=True)
    bins.mkdir(exist_ok=True)
    pin = ["taskset", "-c", a.cpu]

    # what is measured: the variants, then the benchmark itself
    progs = {}  # name -> (exe, what)
    for n, (desc, body, flags, trees) in VARIANTS.items():
        c = src / f"{n}.c"
        c.write_text(HEAD % dict(name=n, desc=desc, body="            " + body, trees=trees))
        exe = bins / n
        r = sh([a.cc, "-O3", "-march=native", *flags, str(c), "-o", str(exe)])
        if r.returncode:
            failed(n, r.stdout + r.stderr)
            continue
        progs[n] = (exe, desc)
    exe = bins / "fenwick-c"
    r = sh([a.cc, "-O3", "-march=native", str(ROOT / "bench/fenwick/main.c"), "-o", str(exe)])
    if r.returncode == 0:
        progs["fenwick-c"] = (exe, "bench/fenwick in C (updates and prefix sums)")
    else:
        failed("fenwick-c", r.stdout + r.stderr)
    r = sh([a.mimic, "build", str(ROOT / "bench/fenwick/main.mim"), "--emit-json"])
    if r.returncode == 0:
        progs["fenwick-mimic"] = (Path(json.loads(r.stdout)["artifacts"][0]["path"]),
                                  "bench/fenwick in Mimic (updates and prefix sums)")
    else:
        failed("fenwick-mimic", r.stdout + r.stderr)
    if not progs:
        sys.exit("::error::no program built: nothing to measure")

    # the instructions of each update loop, for reading next to the counts
    with open(out / "disasm.txt", "w") as f:
        for n, (exe, _) in progs.items():
            d = sh(["objdump", "-d", "--no-show-raw-insn", "-M", "intel", str(exe)]).stdout
            m = re.search(r"\n[0-9a-f]+ <main>:\n(.*?)\n\n", d, re.S)
            f.write(f"## {n}\n{m.group(1) if m else '(no main)'}\n\n")

    # time: best of N, in turns
    best = {n: float("inf") for n in progs}
    outputs = {}
    for k in range(a.times):
        order = list(progs) if k % 2 == 0 else list(progs)[::-1]
        for n in order:
            t = time.perf_counter()
            r = sh([*pin, str(progs[n][0])])
            best[n] = min(best[n], time.perf_counter() - t)
            outputs[n] = r.stdout.strip()

    # count
    ok, dropped = usable(WANTED if zen5() else GENERIC)
    base = [e for e in ("cycles", "instructions") if e in ok]
    rest = [e for e in ok if e not in base]
    groups = [base + rest[i:i + PER_GROUP] for i in range(0, len(rest), PER_GROUP)] or [base]
    events_note = (f"Counted: {', '.join(ok) or 'none'}.\n\n"
                   f"Dropped (perf, alone): {', '.join(f'{e} {w}' for e, w in dropped.items()) or 'none'}.\n")
    print(events_note)
    counts = {n: {} for n in progs}
    with open(out / "perf-stat.txt", "w") as log:
        log.write(events_note + "\n")
        for n, (exe, _) in progs.items():
            log.write(f"#### {n}\n")
            for g in groups:
                got = perf_stat(exe, g, pin, a.reps, log)
                if any(e not in got for e in g):
                    # a group is all or nothing: the same events, not grouped
                    # (perf shares the counters out in time and scales)
                    log.write("(not all counted as a group: again, ungrouped)\n")
                    got = perf_stat(exe, g, pin, a.reps, log, grouped=False)
                for ev, v in got.items():
                    counts[n].setdefault(ev, v)
    (out / "counts.json").write_text(json.dumps({"zen5": zen5(), "ms": {n: best[n] * 1000 for n in progs},
                                                 "outputs": outputs, "counts": counts}, indent=1))

    # the table
    def per(c, ev, base, scale):
        if ev in c and c.get(base):
            return f"{c[ev] / c[base] * scale:.1f}"
        return "—"

    lines = []
    lines.append("| Program | ms | Gcycles | IPC | br miss /k instr | STLF hits /k instr | STLF fails /k instr "
                 "| resyncs /k instr | LQ stall % cyc | SQ stall % cyc | flush recovery % cyc | ROB full % cyc "
                 "| retiring % | frontend % | backend % | bad spec % | backend: loads % | L1D fills from beyond /k instr |")
    lines.append("|" + "---|" * 18)
    for n in progs:
        c = counts[n]
        slots = 8 * c["cycles"] if c.get("cycles") else 0
        sl = lambda ev: f"{c[ev] / slots * 100:.1f}" if slots and ev in c else "—"
        bad = (f"{(c['de_src_op_disp.all'] - c['ex_ret_ops']) / slots * 100:.1f}"
               if slots and "de_src_op_disp.all" in c and "ex_ret_ops" in c else "—")
        lines.append(" | ".join([
            f"| {n}", f"{best[n] * 1000:.1f}",
            f"{c['cycles'] / 1e9:.2f}" if "cycles" in c else "—",
            f"{c['instructions'] / c['cycles']:.2f}" if c.get("cycles") and "instructions" in c else "—",
            per(c, "branch-misses", "instructions", 1000),
            per(c, "ls_stlf", "instructions", 1000),
            per(c, "ls_bad_status2.stli_other", "instructions", 1000),
            per(c, "bp_redirects.resync", "instructions", 1000),
            per(c, "de_dispatch_stall_cycle_dynamic_tokens_part1.load_queue_rsrc_stall", "cycles", 100),
            per(c, "de_dispatch_stall_cycle_dynamic_tokens_part1.store_queue_rsrc_stall", "cycles", 100),
            per(c, "de_dispatch_stall_cycle_dynamic_tokens_part2.ex_flush_recovery", "cycles", 100),
            per(c, "de_dispatch_stall_cycle_dynamic_tokens_part2.retq", "cycles", 100),
            sl("ex_ret_ops"), sl("de_no_dispatch_per_slot.no_ops_from_frontend"),
            sl("de_no_dispatch_per_slot.backend_stalls"), bad,
            per(c, "ex_no_retire.load_not_complete", "ex_no_retire.not_complete", 100),
            per(c, "ls_dmnd_fills_from_sys.all", "instructions", 1000),
        ]) + " |")
    lines.append("")
    for n in progs:
        lines.append(f"- **{n}**: {progs[n][1]}; prints `{outputs.get(n, '')}`")
    if not zen5():
        lines.append("\nNot a Zen 5 CPU: only cycles, instructions and branch misses were counted.")
    table = "\n".join(lines) + "\n\n" + events_note
    (out / "summary.md").write_text(table)
    print(table)
    if not any(c.get("cycles") for c in counts.values()):
        sys.exit("::error::perf counted nothing (see perf-stat.txt)")

    # where the cycles go in the update loops: the tight one, the one that
    # gains from extra work, and Mimic's
    with open(out / "annotate.txt", "w") as f:
        for n in ("fwa", "fwe", "fenwick-mimic"):
            if n not in progs:
                continue
            data = out / f"{n}.perf.data"
            rec = sh(["perf", "record", "-q", "-o", str(data), "-e", "cycles", "--", *pin, str(progs[n][0])])
            ann = sh(["perf", "annotate", "-i", str(data), "--stdio", "-M", "intel"])
            f.write(f"#### {n}\n{rec.stderr}{ann.stdout[:60000]}{ann.stderr[-2000:]}\n")
            data.unlink(missing_ok=True)


if __name__ == "__main__":
    main()

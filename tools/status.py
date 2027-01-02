#!/usr/bin/env python3
"""A one-page status for each step not yet released: docs/status/<step>.md
(`0-4-10.md`), written from three places:

* the step's row in docs/versions/ (its items and what "done" means),
* the gap rows of docs/gaps/ whose last cell names the step, each with its
  one-line state (`**Now:** ...`, see tools/docparts.py),
* the entries of changes/ and of CHANGELOG.md's Unreleased section that
  name the step.

A step is released once CHANGELOG.md has a `## <version>` heading for it.
The pages are written when the changelog is gathered (`tools/changelog.py`),
like docs/gaps.md, and `--check` refuses a page edited by hand.

    tools/status.py write            # every page, and the index docs/status/README.md
    tools/status.py check [--base=REF] [--strict]
"""
import html
import re
import sys
from pathlib import Path

sys.dont_write_bytecode = True
sys.path.insert(0, str(Path(__file__).resolve().parent))
import docparts  # noqa: E402

ROOT = Path(__file__).resolve().parent.parent
OUT = "docs/status"
STEP = re.compile(r'<a id="step-\d+-\d+-\d+"></a>\*\*(\d+\.\d+\.\d+)\*\*$')


def released(root):
    text = (root / "CHANGELOG.md").read_text(encoding="utf-8")
    return set(re.findall(r"^## (\d+\.\d+\.\d+)\b", text, re.M))


def plain(text, width=220):
    t = re.sub(r"<[^>]+>", "", text)
    t = re.sub(r"\[([^\]]+)\]\([^)]*\)", r"\1", t).replace("**", "").strip()
    t = html.unescape(t)
    return t if len(t) <= width else t[: width - 1].rstrip() + "…"


def entries(root):
    """Lines of changes/ and of CHANGELOG.md's Unreleased section that are entries."""
    out = []
    for p in sorted((root / "changes").glob("*.md")):
        if p.name != "README.md":
            body = p.read_text(encoding="utf-8").split("\nGaps")[0].split("\nAudit")[0]
            out += [l for l in body.splitlines() if l.startswith("- ")]
    text = (root / "CHANGELOG.md").read_text(encoding="utf-8")
    m = re.search(r"^## Unreleased[^\n]*\n(.*?)(?=^## )", text, re.M | re.S)
    if m:
        out += [l for l in m.group(1).splitlines() if l.startswith("- ")]
    seen, res = set(), []
    for l in out:
        if l not in seen:
            seen.add(l)
            res.append(l)
    return res


def steps(root):
    """(version, title, [item texts], done-when text) for each step row."""
    parts, _ = docparts.load("versions", root)
    out = []
    for p in parts:
        if not p.row:
            continue
        cs = docparts.cells(p.lines[0])
        m = STEP.match(cs[0])
        if not m:
            continue
        t = re.match(r"\*\*(.+?)\*\*", cs[1]) if len(cs) > 1 else None
        items = [plain(x, 260) for x in re.findall(r"<li>(.*?)</li>", cs[1], re.S)] if len(cs) > 1 else []
        done = plain(cs[2], 1200) if len(cs) > 2 else ""
        out.append((m.group(1), plain(t.group(1), 120) if t else "", items, done))
    return out


def page(version, title, items, done, gaps, ents):
    lines = [f"# Step {version}: {title}", "",
             "Written by `tools/status.py` from [versions.md](../versions.md), [gaps.md](../gaps.md) and the changelog entries that name the step; do not edit it by hand.", ""]
    lines += ["## Plan", ""] + ([f"- {x}" for x in items] or ["- (no list of items in the step's row)"]) + [""]
    if done:
        lines += ["## Done when", "", done, ""]
    opened = [g for g in gaps if not g[0].startswith("closed")]
    closed = [g for g in gaps if g[0].startswith("closed")]
    lines += [f"## Gaps naming this step ({len(opened)} not closed, {len(closed)} closed)", ""]
    lines += [f"- {s.rstrip('.')}: {t}" for s, t in opened + closed] or ["- none"]
    lines += ["", f"## Changes naming this step ({len(ents)})", ""]
    lines += [f"{e}" for e in ents] or ["- none yet"]
    return "\n".join(lines) + "\n"


def build(root=None):
    """{path relative to the root: text} of every page."""
    root = root or ROOT
    done = released(root)
    gparts, _ = docparts.load("gaps", root)
    grows = []
    for p in docparts.gap_rows(gparts):
        cs = docparts.cells(p.lines[0])
        grows.append((cs[0], cs[-1]))
    ents = entries(root)
    pages, index = {}, []
    for version, title, items, dw in steps(root):
        if version in done:
            continue
        pat = re.compile(r"(?<![\d.])" + re.escape(version) + r"(?![\d]|\.\d)")
        gaps = [(docparts.state_of(last) or "no state", plain(first, 110)) for first, last in grows if pat.search(last)]
        se = [e for e in ents if pat.search(e)]
        name = version.replace(".", "-")
        pages[f"{OUT}/{name}.md"] = page(version, title, items, dw, gaps, se)
        index.append(f"- [{version}]({name}.md): {title} ({len(gaps)} gaps, {len(se)} changes)")
    pages[f"{OUT}/README.md"] = "# Status of the steps not yet released\n\nOne page for each, written by `tools/status.py`.\n\n" + "\n".join(index) + "\n"
    return pages


def write(root=None):
    root = root or ROOT
    pages = build(root)
    d = root / OUT
    d.mkdir(parents=True, exist_ok=True)
    for old in d.glob("*.md"):
        if f"{OUT}/{old.name}" not in pages:
            old.unlink()
    for rel, text in pages.items():
        (root / rel).write_text(text, encoding="utf-8")
    return len(pages)


def check(base=None, strict=False, root=None):
    """(errors, notes): a page is the one its sources give, or (not `strict`)
    one the change does not touch."""
    root = root or ROOT
    bad, notes = [], []
    for rel, want in build(root).items():
        f = root / rel
        have = f.read_text(encoding="utf-8") if f.exists() else None
        if have == want:
            continue
        if strict:
            bad.append(f"{rel} is not the page its sources give: run `python3 tools/status.py write`")
            continue
        old = docparts.git("show", f"{base}:{rel}") if base else None
        if have is not None and old is not None and old != have:
            bad.append(f"{rel} is written by tools/status.py: change its sources, not the page (it is written again when the changelog is gathered)")
        else:
            notes.append(f"{rel} will change when next written by tools/status.py")
    return bad, notes


def main():
    args = sys.argv[1:]
    cmd = args[0] if args else "check"
    if cmd == "write":
        print(f"{write()} pages written in {OUT}/")
    elif cmd == "check":
        base = next((a.split("=", 1)[1] for a in args if a.startswith("--base=")), None)
        bad, notes = check(docparts.base_ref(base), "--strict" in args)
        for n in notes:
            print(n)
        if bad:
            sys.exit("\n".join(bad))
        print("docs/status/: pages match their sources")
    else:
        sys.exit(__doc__)


if __name__ == "__main__":
    main()

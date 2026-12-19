#!/usr/bin/env python3
"""Changelog fragments: one file per change, gathered into CHANGELOG.md.

Each pull request adds its entry as a file of its own in changes/ (named
after its branch, `perf-char-compare.md`), so changes merged one after
another never touch the same lines:

    Changed
    - What a user sees, as it would read in CHANGELOG.md.

The first line names the section of **Unreleased** (Added, Changed or
Fixed); the rest goes in as written, one or more `- ` entries.

    tools/changelog.py           # gather: into CHANGELOG.md, fragments removed
    tools/changelog.py --check   # each fragment well formed (nothing changed)

The release workflow gathers before it reads the notes; gathering in a
commit of its own before a tag keeps CHANGELOG.md itself up to date.
"""
import re
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
CHANGES = ROOT / "changes"
CHANGELOG = ROOT / "CHANGELOG.md"
SECTIONS = ("Added", "Changed", "Fixed")


def fragments():
    """(path, section, body) for each fragment, in file-name order."""
    out, bad = [], []
    for p in sorted(CHANGES.glob("*.md")):
        if p.name == "README.md":
            continue
        lines = p.read_text(encoding="utf-8").strip().splitlines()
        section = lines[0].strip() if lines else ""
        body = "\n".join(lines[1:]).strip()
        if section not in SECTIONS:
            bad.append(f"{p.relative_to(ROOT)}: the first line must be one of {', '.join(SECTIONS)} (is {section!r})")
        elif not body.startswith("- "):
            bad.append(f"{p.relative_to(ROOT)}: the entry must start with `- `")
        else:
            out.append((p, section, body))
    return out, bad


def gather(text, frags):
    """CHANGELOG.md's text with each fragment at the top of its section of
    Unreleased (a missing section made, in the order Added, Changed, Fixed)."""
    m = re.search(r"^## Unreleased[^\n]*\n", text, re.M)
    if not m:
        sys.exit("CHANGELOG.md has no `## Unreleased` section")
    start = m.end()
    nxt = re.search(r"^## ", text[start:], re.M)
    end = start + nxt.start() if nxt else len(text)
    part = text[start:end]
    for section in reversed(SECTIONS):
        bodies = [b for _, s, b in frags if s == section]
        if not bodies:
            continue
        add = "\n".join(bodies) + "\n"
        h = re.search(r"^### " + section + r"[^\n]*\n\n?", part, re.M)
        if h:
            part = part[: h.end()] + add + part[h.end():]
        else:
            # before the first later section, or at the end
            later = [re.search(r"^### " + s + r"\b", part, re.M) for s in SECTIONS[SECTIONS.index(section) + 1:]]
            later = [x.start() for x in later if x]
            at = min(later) if later else len(part)
            head, tail = part[:at].rstrip("\n"), part[at:].lstrip("\n")
            part = head + f"\n\n### {section}\n\n{add}" + ("\n" + tail if tail else "")
    return text[:start] + part + text[end:]


def main():
    frags, bad = fragments()
    if bad:
        print("\n".join(bad), file=sys.stderr)
        sys.exit(1)
    if "--check" in sys.argv[1:]:
        print(f"{len(frags)} changelog fragment(s), all well formed")
        return
    if not frags:
        print("no changelog fragments to gather")
        return
    text = CHANGELOG.read_text(encoding="utf-8")
    CHANGELOG.write_text(gather(text, frags), encoding="utf-8")
    for p, _, _ in frags:
        p.unlink()
    print(f"gathered {len(frags)} changelog fragment(s) into CHANGELOG.md")


if __name__ == "__main__":
    main()

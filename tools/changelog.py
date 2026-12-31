#!/usr/bin/env python3
"""Changelog fragments: one file per change, gathered into CHANGELOG.md.

Each pull request adds its entry as a file of its own in changes/ (named
after its branch, `perf-char-compare.md`), so changes merged one after
another never touch the same lines:

    Changed
    - What a user sees, as it would read in CHANGELOG.md.

The first line names the section of **Unreleased** (Added, Changed or
Fixed); the rest goes in as written, one or more `- ` entries. A fragment
that belongs in several sections says each on a line of its own, bare, and
its entries go under the last one named:

    Added
    - A new thing.

    Fixed
    - An old thing that no longer breaks.

A section word that is not alone on its line (`Changed:`, `Fixed -`) is
refused, as is an entry before the first header or text that is not an entry.

A change that also moves a row of a table in docs/gaps.md or docs/versions.md
says so after its entries, under a line `Gaps` (or `Audit`), so the tables
are written once, at the release, and pull requests never meet in them:

    Gaps
    - set gaps | text found in one row | the row's new last cell
    - add versions | heading of the table | cell | cell

`set` replaces the last cell of the one table row (of docs/<file>.md) that
contains the text (two fragments setting one row are refused: one of them
would undo the other); `add` appends a row to the first table under the heading
that starts with the given words. Cells are separated by ` | `.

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
TABLE_HEADS = ("Gaps", "Audit")
TABLE_FILES = ("gaps", "versions")


def split_tables(body):
    """(entries, table lines): the `Gaps` / `Audit` block ends the entries."""
    lines = body.splitlines()
    for i, l in enumerate(lines):
        if l.strip() in TABLE_HEADS:
            return "\n".join(lines[:i]).strip(), [x.strip() for x in lines[i + 1:] if x.strip()]
    return body.strip(), []


def parse_edit(line):
    """(verb, file, cells) of one line of a `Gaps` block, or an error text."""
    m = re.match(r"^- (set|add) (\w+) \| (.+)$", line)
    if not m or m.group(2) not in TABLE_FILES:
        return f"{line!r}: expected `- set|add {'|'.join(TABLE_FILES)} | cell | ...`"
    cells = [c.strip() for c in m.group(3).split(" | ")]
    if len(cells) < 2 or not all(cells):
        return f"{line!r}: needs at least two cells separated by ` | `"
    return m.group(1), m.group(2), cells


def apply_edit(texts, edit):
    """`texts` ({file: text}) with one edit applied; an error text if it does not fit."""
    verb, f, cells = edit
    text = texts[f]
    lines = text.split("\n")
    if verb == "set":
        hits = [i for i, l in enumerate(lines) if l.startswith("|") and cells[0] in l]
        if len(hits) != 1:
            return f"docs/{f}.md: {len(hits)} table rows contain {cells[0]!r} (must be one)"
        if len(cells) != 2:
            return f"set {f}: give the text to find and the new last cell, two cells"
        row = lines[hits[0]].rstrip()
        cut = row[:-1].rstrip().rfind("|") if row.endswith("|") else row.rfind("|")
        lines[hits[0]] = row[: cut + 1] + " " + cells[1] + (" |" if row.endswith("|") else "")
    else:
        heads = [i for i, l in enumerate(lines) if re.match(r"^#+ ", l) and l.lstrip("# ").startswith(cells[0])]
        if len(heads) != 1:
            return f"docs/{f}.md: {len(heads)} headings start with {cells[0]!r} (must be one)"
        i = heads[0] + 1
        while i < len(lines) and not lines[i].startswith("|"):
            if lines[i].startswith("#"):
                return f"docs/{f}.md: no table under {cells[0]!r}"
            i += 1
        while i < len(lines) and lines[i].startswith("|"):
            i += 1
        lines.insert(i, "| " + " | ".join(cells[1:]) + " |")
    texts[f] = "\n".join(lines)
    return None


def split_sections(body):
    """([(section, entries text)], errors) of a fragment's text before its `Gaps`.

    A line that is a section word alone starts a block; lines before the first
    header or text outside an entry are errors, as is a section word that
    is not alone on its line."""
    blocks, errs, cur = [], [], None
    for l in body.splitlines():
        t = l.strip()
        if not t:
            if cur is not None:
                cur[1].append("")
            continue
        if l.rstrip() in SECTIONS:
            cur = (l.rstrip(), [])
            blocks.append(cur)
        elif re.match(r"^(%s)\b" % "|".join(SECTIONS), t) and not t.startswith("- "):
            errs.append(f"{t!r}: a section word starts a line only alone (`Added`, `Changed` or `Fixed`); inside entries write it after `- `")
        elif cur is None:
            errs.append(f"{t!r}: before the first section line ({', '.join(SECTIONS)})")
        elif t.startswith("- ") or l[0] in " \t":
            cur[1].append(l)
        else:
            errs.append(f"{t!r}: an entry must start with `- `")
    return [(s, "\n".join(ls).strip()) for s, ls in blocks], errs


def fragments():
    """(path, [(section, entries)], table edits) for each fragment, in file-name order."""
    out, bad = [], []
    for p in sorted(CHANGES.glob("*.md")):
        if p.name == "README.md":
            continue
        rel = p.relative_to(ROOT)
        text = p.read_text(encoding="utf-8").strip()
        body, table = split_tables(text)
        blocks, errs = split_sections(body)
        bad += [f"{rel}: {e}" for e in errs]
        edits = []
        for l in table:
            e = parse_edit(l)
            if isinstance(e, str):
                bad.append(f"{rel}: {e}")
            else:
                edits.append(e)
        if errs:
            continue
        if not blocks:
            bad.append(f"{rel}: the first line must be one of {', '.join(SECTIONS)}")
        elif any(b and not b.startswith("- ") for _, b in blocks):
            bad.append(f"{rel}: the entry must start with `- `")
        elif not any(b for _, b in blocks) and not table:
            bad.append(f"{rel}: the entry must start with `- `")
        else:
            out.append((p, blocks, edits))
    return out, bad


def row_set(texts, edit):
    """The row a `set` edit changes, as (file, the row without its last
    cell), the same before and after any `set` of it; None for an `add` or
    an edit that does not fit."""
    verb, f, cells = edit
    if verb != "set":
        return None
    hits = [l.rstrip() for l in texts[f].split("\n") if l.startswith("|") and cells[0] in l]
    if len(hits) != 1:
        return None
    row = hits[0]
    cut = row[:-1].rstrip().rfind("|") if row.endswith("|") else row.rfind("|")
    return f, row[:cut]


def tables(frags):
    """The tables' texts with every fragment's edits applied, and the errors.
    Two fragments that set the same row are refused: each pull request
    would write the row's status without the other's, and whichever is
    gathered last wins; one fragment says both."""
    texts = {f: (ROOT / "docs" / f"{f}.md").read_text(encoding="utf-8") for f in TABLE_FILES}
    bad = []
    owner = {}
    for p, _, edits in frags:
        rel = p.relative_to(ROOT)
        for e in edits:
            row = row_set(texts, e)
            if row and owner.get(row, rel) != rel:
                bad.append(f"{rel}: sets the same row of docs/{e[1]}.md as {owner[row]} ({e[2][0]!r}): two fragments may not set one row; say both changes in one of them")
            elif row:
                owner[row] = rel
            err = apply_edit(texts, e)
            if err:
                bad.append(f"{rel}: {err}")
    return texts, bad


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
        bodies = [b for _, bl, _ in frags for s, b in bl if s == section and b]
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
    texts, bad = tables(frags)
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
    for f, t in texts.items():
        (ROOT / "docs" / f"{f}.md").write_text(t, encoding="utf-8")
    for p, _, _ in frags:
        p.unlink()
    print(f"gathered {len(frags)} changelog fragment(s) into CHANGELOG.md")


if __name__ == "__main__":
    main()

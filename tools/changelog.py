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

docs/gaps.md and docs/versions.md are written from one file per row and per
section, in docs/gaps/ and docs/versions/ (tools/docparts.py). A change that
closes, moves or adds a row edits or adds that row's file; or it says so
after its entries, under a line `Gaps` (or `Audit`), and the row's file is
changed when the fragments are gathered:

    Gaps
    - set gaps | text found in one row | the row's new last cell
    - add versions | heading of the table | cell | cell

`set` replaces the last cell of the one table row (a file of docs/<file>/)
that contains the text (two fragments setting one row are refused: one of
them would undo the other); `add` appends a row, as a new file, to the first
table under the heading that starts with the given words. Cells are
separated by ` | `.

Gathering also writes the two pages from their files; a pull request does
not, so two never meet in them. `--check` refuses a page a change edited
that is not the one its files give (`--strict`: any such page, for a pull
request into main; `--base=REF`: what the change is compared with, else
where HEAD left origin/dev).

    tools/changelog.py           # gather: into CHANGELOG.md, fragments removed, pages written
    tools/changelog.py --check   # each fragment well formed, the pages (nothing changed)

A release's section of CHANGELOG.md starts with a `### Summary` of exactly
three bullets for users, one line each, and the details (`### Added`,
`### Changed`, `### Fixed`) after it. The summary is written once, in the
commit that gathers the fragments before a tag (fragments are gathered below
it). `--check` refuses a summary of any other size, and a version after
0.4.9 without one; `--strict` (a pull request into main) also asks it of
Unreleased when Unreleased has entries.

The release workflow gathers before it reads the notes; gathering in a
commit of its own before a tag keeps CHANGELOG.md itself up to date.
"""
import re
import sys
from pathlib import Path

sys.dont_write_bytecode = True
sys.path.insert(0, str(Path(__file__).resolve().parent))
import docparts  # noqa: E402  (tools/docparts.py)
import status  # noqa: E402  (tools/status.py)

ROOT = Path(__file__).resolve().parent.parent
CHANGES = ROOT / "changes"
CHANGELOG = ROOT / "CHANGELOG.md"
SECTIONS = ("Added", "Changed", "Fixed")
TABLE_HEADS = ("Gaps", "Audit")
TABLE_FILES = ("gaps", "versions")
SUMMARY_FROM = (0, 4, 9)  # versions after this one have a summary
SUMMARY_BULLETS = 3
SUMMARY_WIDTH = 200


def check_summary(text, strict=False):
    """Errors: each section's `### Summary` has exactly three one-line
    bullets; a version after 0.4.9 has one (Unreleased too, if `strict` and
    it has entries)."""
    bad = []
    heads = list(re.finditer(r"^## (Unreleased|(\d+)\.(\d+)\.(\d+))[^\n]*$", text, re.M))
    for i, m in enumerate(heads):
        body = text[m.end(): heads[i + 1].start() if i + 1 < len(heads) else len(text)]
        name = m.group(1)
        sm = re.search(r"^### Summary[^\n]*\n(.*?)(?=^### |\Z)", body, re.M | re.S)
        if sm:
            lines = [l for l in sm.group(1).splitlines() if l.strip()]
            good = [l for l in lines if l.startswith("- ")]
            if len(good) != SUMMARY_BULLETS or len(lines) != len(good):
                bad.append(f"CHANGELOG.md: {name}'s Summary is exactly {SUMMARY_BULLETS} bullets of one line each (`- `), found {len(lines)} lines")
            elif any(len(l) > SUMMARY_WIDTH for l in good):
                bad.append(f"CHANGELOG.md: {name}'s Summary bullets are at most {SUMMARY_WIDTH} characters")
        elif name == "Unreleased":
            if strict and re.search(r"^- ", body, re.M):
                bad.append("CHANGELOG.md: Unreleased has entries but no `### Summary` of three bullets for users (asked before a merge into main)")
        elif tuple(int(x) for x in m.group(2, 3, 4)) > SUMMARY_FROM:
            bad.append(f"CHANGELOG.md: {name} has no `### Summary` of three bullets for users")
    return bad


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


def apply_edit(parts, edit):
    """`parts` ({file: [docparts.Part]}, the files of docs/<file>/) with one
    edit applied (a changed or new file marked `changed`); an error text if
    it does not fit."""
    verb, f, cells = edit
    ps = parts[f]
    if verb == "set":
        hits = [p for p in ps if p.row and cells[0] in p.lines[0]]
        if len(hits) != 1:
            return f"docs/{f}/: {len(hits)} table rows contain {cells[0]!r} (must be one)"
        if len(cells) != 2:
            return f"set {f}: give the text to find and the new last cell, two cells"
        p = hits[0]
        row = p.lines[0].rstrip()
        cut = row[:-1].rstrip().rfind("|") if row.endswith("|") else row.rfind("|")
        p.lines = [row[: cut + 1] + " " + cells[1] + (" |" if row.endswith("|") else "")]
        p.changed = True
        return None
    heads = [i for i, p in enumerate(ps) if not p.row and docparts.HEADING.match(p.lines[0])
             and p.lines[0].lstrip("# ").startswith(cells[0])]
    if len(heads) != 1:
        return f"docs/{f}/: {len(heads)} headings start with {cells[0]!r} (must be one)"
    i = heads[0]
    sec = ps[i].section
    # the first table of the section: a text ending with a table's header, its rows after it
    while i < len(ps) and ps[i].section == sec and not (not ps[i].row and docparts.SEPARATOR.match(ps[i].lines[-1])):
        i += 1
    if i == len(ps) or ps[i].section != sec:
        return f"docs/{f}/: no table under {cells[0]!r}"
    while i + 1 < len(ps) and ps[i + 1].row:
        i += 1
    nxt = ps[i + 1] if i + 1 < len(ps) and ps[i + 1].section == sec else None
    num = docparts.between(docparts.number(ps[i].name), docparts.number(nxt.name) if nxt else None)
    row = "| " + " | ".join(cells[1:]) + " |"
    p = docparts.Part(sec, f"{docparts.fmt(num)}-{docparts.slug(cells[1])}.md", [row])
    p.changed = True
    ps.insert(i + 1, p)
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


def row_set(parts, edit):
    """The file a `set` edit changes, as (file, section, name); None for an
    `add` or an edit that does not fit."""
    verb, f, cells = edit
    if verb != "set":
        return None
    hits = [p for p in parts[f] if p.row and cells[0] in p.lines[0]]
    if len(hits) != 1:
        return None
    return f, hits[0].section, hits[0].name


def tables(frags):
    """The files of docs/gaps/ and docs/versions/ ({file: [docparts.Part]})
    with every fragment's edits applied, and the errors. Two fragments that
    set the same row are refused: each pull request would write the row's
    status without the other's, and whichever is gathered last wins; one
    fragment says both."""
    parts, bad = {}, []
    for f in TABLE_FILES:
        parts[f], errs = docparts.load(f, ROOT)
        bad += errs
    if bad:
        return parts, bad
    owner = {}
    for p, _, edits in frags:
        rel = p.relative_to(ROOT)
        for e in edits:
            row = row_set(parts, e)
            if row and owner.get(row, rel) != rel:
                bad.append(f"{rel}: sets the same row of docs/{e[1]}/ as {owner[row]} ({e[2][0]!r}): two fragments may not set one row; say both changes in one of them")
            elif row:
                owner[row] = rel
            err = apply_edit(parts, e)
            if err:
                bad.append(f"{rel}: {err}")
    # a row a fragment sets or adds without its own `**Now:**` line gets one from what it says
    docparts.fill_states(parts["gaps"], only_changed=True)
    return parts, bad


def write_docs(parts):
    """The changed files of docs/gaps/ and docs/versions/, then the pages."""
    for f, ps in parts.items():
        for p in ps:
            if getattr(p, "changed", False):
                (ROOT / "docs" / f / p.section / p.name).write_text(p.text(), encoding="utf-8")
        docparts.page(f, ROOT).write_text(docparts.render(ps), encoding="utf-8")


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
    args = sys.argv[1:]
    frags, bad = fragments()
    if bad:
        print("\n".join(bad), file=sys.stderr)
        sys.exit(1)
    parts, bad = tables(frags)
    if bad:
        print("\n".join(bad), file=sys.stderr)
        sys.exit(1)
    if "--check" in args:
        base = next((a.split("=", 1)[1] for a in args if a.startswith("--base=")), None)
        base = docparts.base_ref(base)
        strict = "--strict" in args
        bad, notes = docparts.check_pages(base=base, strict=strict)
        b2, n2 = status.check(base, strict)
        bad += b2 + check_summary(CHANGELOG.read_text(encoding="utf-8"), strict)
        notes += n2
        for n in notes:
            print(n)
        if bad:
            print("\n".join(bad), file=sys.stderr)
            sys.exit(1)
        print(f"{len(frags)} changelog fragment(s), all well formed")
        return
    write_docs(parts)
    if not frags:
        status.write()
        print("no changelog fragments to gather (docs/gaps.md, docs/versions.md and docs/status/ written)")
        return
    text = CHANGELOG.read_text(encoding="utf-8")
    CHANGELOG.write_text(gather(text, frags), encoding="utf-8")
    for p, _, _ in frags:
        p.unlink()
    status.write()
    print(f"gathered {len(frags)} changelog fragment(s) into CHANGELOG.md")


if __name__ == "__main__":
    main()

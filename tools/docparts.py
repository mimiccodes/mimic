#!/usr/bin/env python3
"""docs/gaps.md and docs/versions.md, written from one file per row.

Each of the two pages is kept as a folder of small files, so pull requests
that change different rows or sections never touch the same file:

    docs/gaps/                          docs/versions/
      010-known-gaps/                     ...
        010-text.md                       090-0-4-fast-by-default-and-a-richer/
        020-string-escape-for-esc.md        010-text.md
        030-include-stdlib-h-failed.md      020-0-4-0.md
        ...                                 030-0-4-1.md
      020-found-by-first-users/             ...

* One folder per heading, in the page's order; its files in order after it.
* A file holding one line that starts with `|` is a row of a table: a gap,
  a step, an item of an audit. Any other file is text: the heading, the
  prose under it, and a table's first two lines (its header) where a table
  follows.
* Folders and files are ordered by the number their name starts with,
  compared part by part (`230` < `230.5` < `231` < `240`), so a row or a
  section fits between two others without renaming either; the rest of the
  name says what is in it and orders files of the same number.
* A gap row (a table whose header starts with `Gap`) begins its last cell with
  a one-line current state, `**Now:** closed in 0.4.8.<br>`, above the
  dated history that follows; `check` asks it of every row a change adds or
  edits (of every row with `--strict`); `states` writes a first line for the
  rows that lack one.
* The page is the files put together: nothing between rows, or between a
  table's header and its first row; one blank line before every other file.

    tools/docparts.py write         # docs/gaps.md and docs/versions.md from the folders
    tools/docparts.py check         # the folders well formed, the pages written from them
    tools/docparts.py states        # a first `**Now:**` line on each gap row without one
    tools/docparts.py split         # the folders from the pages (made once; --force to redo)

`tools/changelog.py` writes the pages when it gathers, and checks them with
`--check`: a page must be the one its files give, or, on `dev`, at least
not edited by the pull request (the pages are written once per gathering,
like CHANGELOG.md, so two pull requests never meet in them).
"""
import re
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
DOCS = ("gaps", "versions")
HEADING = re.compile(r"^#{1,6} ")
NAME = re.compile(r"^(\d+(?:\.\d+)*)-(.+)$")
SEPARATOR = re.compile(r"^\|[-:| ]+\|?$")


def is_row(line):
    return line.startswith("|")


def slug(text, words=8, width=56):
    text = re.sub(r"<[^>]*>", " ", text)
    text = re.sub(r"^#+ ", "", text)
    s = re.sub(r"[^a-z0-9]+", "-", text.lower()).strip("-")
    s = "-".join(s.split("-")[:words])[:width].strip("-")
    return s or "row"


def order_key(name):
    """The order of a folder or a file: its number, part by part, then its name."""
    m = NAME.match(name)
    if not m:
        return ((1 << 62,), name)
    return (tuple(int(x) for x in m.group(1).split(".")), name)


def number(name):
    return order_key(name)[0]


def between(a, b):
    """A number (tuple) after `a` and before `b` (None: nothing after)."""
    if b is None:
        return (a[0] + 10,)
    if b[0] - a[0] >= 2:
        return ((a[0] + b[0]) // 2,)
    c = a + (5,)
    while not c < b:
        c = c[:-1] + (0, 5)
    return c


def fmt(num):
    return ".".join(f"{n:03d}" if i == 0 else str(n) for i, n in enumerate(num))


class Part:
    """One file: its path (folder name, file name), its lines."""

    def __init__(self, section, name, lines):
        self.section, self.name, self.lines = section, name, lines

    @property
    def row(self):
        return len(self.lines) == 1 and is_row(self.lines[0])

    def text(self):
        return "\n".join(self.lines) + "\n"


# --- the page from its files ------------------------------------------------

def render(parts):
    out = []
    for i, p in enumerate(parts):
        if i and not p.row:
            out.append("\n")
        out.append(p.text())
    return "".join(out)


def load(doc, root=None):
    """The files of docs/<doc>/ in order, and the errors found in them."""
    base = (root or ROOT) / "docs" / doc
    parts, bad = [], []
    if not base.is_dir():
        return parts, [f"docs/{doc}/ is missing"]
    for d in sorted((x for x in base.iterdir() if not x.name.startswith(".")), key=lambda x: order_key(x.name)):
        rel = f"docs/{doc}/{d.name}"
        if not d.is_dir():
            bad.append(f"{rel}: a file outside a section's folder")
            continue
        if not NAME.match(d.name):
            bad.append(f"{rel}: a folder's name starts with its number (`045-found-by-x`)")
        files = sorted((f for f in d.iterdir() if not f.name.startswith(".")), key=lambda x: order_key(x.name))
        for i, f in enumerate(files):
            if not (f.is_file() and f.suffix == ".md" and NAME.match(f.stem)):
                bad.append(f"{rel}/{f.name}: a file's name is its number, a name and `.md` (`045-slow-maps.md`)")
                continue
            raw = f.read_text(encoding="utf-8").replace("\r\n", "\n")
            lines = raw[:-1].split("\n") if raw.endswith("\n") else raw.split("\n")
            p = Part(d.name, f.name, lines)
            if not raw.strip():
                bad.append(f"{rel}/{f.name}: empty")
            elif i == 0 and parts and not HEADING.match(lines[0]):
                bad.append(f"{rel}/{f.name}: a section's first file starts with its heading")
            elif is_row(lines[0]) and not p.row and not (len(lines) == 2 and SEPARATOR.match(lines[1])):
                bad.append(f"{rel}/{f.name}: a row's file holds that one line")
            elif i and HEADING.match(lines[0]):
                bad.append(f"{rel}/{f.name}: a heading starts a folder of its own")
            parts.append(p)
        if not files:
            bad.append(f"{rel}: an empty folder")
    # a row follows a table's header or another row
    for i, p in enumerate(parts):
        if p.row:
            q = parts[i - 1] if i else None
            if q is None or not (q.row or SEPARATOR.match(q.lines[-1])):
                bad.append(f"docs/{doc}/{p.section}/{p.name}: a row not under a table's header or another row")
    return parts, bad


def page(doc, root=None):
    return (root or ROOT) / "docs" / f"{doc}.md"


# --- the one-line current state of a gap row ----------------------------------

NOW = "**Now:** "
NOW_MAX = 160
VERSION = re.compile(r"\b(\d+\.\d+\.\d+)\b")


def cells(row):
    return [c.strip() for c in row.strip().strip("|").split(" | ")]


def gap_rows(parts):
    """The parts that are rows of a table of gaps (its header starts with `Gap`)."""
    head, out = None, []
    for p in parts:
        if not p.row:
            t = p.lines[-2] if len(p.lines) > 1 and SEPARATOR.match(p.lines[-1]) else None
            head = t
        elif head is not None and cells(head)[0] == "Gap":
            out.append(p)
    return out


def state_of(cell):
    """The one-line state at the start of a last cell, or None."""
    if not cell.startswith(NOW):
        return None
    return cell[len(NOW):].split("<br>", 1)[0].strip()


def state_errors(parts, only=None):
    """Gap rows (those in `only`, file names, if given) whose last cell does not
    start with a one-line state."""
    bad = []
    for p in gap_rows(parts):
        if only is not None and (p.section, p.name) not in only:
            continue
        st = state_of(cells(p.lines[0])[-1])
        where = f"docs/gaps/{p.section}/{p.name}"
        if not st:
            bad.append(f"{where}: the last cell starts with a one-line state, `{NOW}closed in 0.4.8.<br>`, above the dated history")
        elif len(st) > NOW_MAX:
            bad.append(f"{where}: the state is one short line (at most {NOW_MAX} characters)")
    return bad


def derive_state(last):
    """A first state line from a last cell that has none: what it already says."""
    m = re.search(r"✅\s*(?:found and fixed in |fixed in |fixed )?(?:in )?(\d+\.\d+\.\d+)?", last[:140])
    if m and "✅" in last[:120]:
        return "closed" + (f" in {m.group(1)}" if m.group(1) else "")
    m = re.match(r"^(?:open, |later |a later )?(\d+\.\d+\.\d+)", last)
    if m:
        return f"not marked closed, assigned to {m.group(1)}"
    c = re.split(r"[;(]|\.(?:\s|$)|:\s", last, 1)[0].strip()[:100].rstrip(" ,:")
    c = c.rstrip(". ")
    return "not marked closed" + (f": {c}" if c else "")


def fill_states(parts, only_changed=False):
    n = 0
    for p in gap_rows(parts):
        if only_changed and not getattr(p, "changed", False):
            continue
        cs = cells(p.lines[0])
        if state_of(cs[-1]) is not None:
            continue
        cs[-1] = f"{NOW}{derive_state(cs[-1])}.<br>{cs[-1]}"
        p.lines = ["| " + " | ".join(cs) + " |"]
        p.changed = True
        n += 1
    return n


def changed_files(base):
    """(section, name) of the files of docs/gaps/ a change adds or edits."""
    out = set()
    lists = [git("diff", "--name-only", base, "--", "docs/gaps"), git("ls-files", "-o", "--exclude-standard", "docs/gaps")]
    for txt in lists:
        for l in (txt or "").split("\n"):
            bits = l.split("/")
            if len(bits) == 4:
                out.add((bits[2], bits[3]))
    return out


# --- the files from the page (made once) -------------------------------------

def split(text):
    """The parts of a page, as a list of (section heading, [lines of one file])."""
    assert text.endswith("\n"), "a page ends with a new line"
    lines = text[:-1].split("\n")
    sections, fence = [], False
    for l in lines:
        if l.startswith("```"):
            fence = not fence
        if (HEADING.match(l) and not fence) or not sections:
            sections.append([])
        sections[-1].append(l)
    raw = []  # (section index, lines, row?)
    for si, sec in enumerate(sections):
        cur, fence = None, False
        i = 0
        while i < len(sec):
            l = sec[i]
            if l.startswith("```"):
                fence = not fence
            if not fence and is_row(l) and cur is not None and cur[-1:] and is_row(cur[-1]) and SEPARATOR.match(cur[-1]):
                # a table's rows, after its header (already in the text)
                while i < len(sec) and is_row(sec[i]):
                    raw.append((si, [sec[i]], True))
                    i += 1
                cur = None
                continue
            if cur is None:
                cur = []
                raw.append((si, cur, False))
            cur.append(l)
            i += 1
    # blank lines ending a section go with the next section's heading
    k = 0
    while k + 1 < len(raw):
        if not raw[k][2] and not raw[k + 1][2] and all(l == "" for l in raw[k][1]):
            raw[k + 1][1][:0] = raw[k][1]
            del raw[k]
        else:
            k += 1
    # one blank line before every part that is not a row is the page's, not the part's
    for k in range(1, len(raw)):
        si, ls, row = raw[k]
        if row:
            continue
        if ls and ls[0] == "":
            ls.pop(0)
        elif raw[k - 1][1] and raw[k - 1][1][-1] == "" and not raw[k - 1][2]:
            raw[k - 1][1].pop()
        else:
            raise SystemExit(f"no blank line before {ls[:1]!r}")
    return sections, raw


def write_split(doc, root=None, force=False):
    root = root or ROOT
    base = root / "docs" / doc
    if base.exists():
        if not force:
            raise SystemExit(f"docs/{doc}/ exists (--force to make it again)")
        for f in sorted(base.rglob("*"), reverse=True):
            f.unlink() if f.is_file() else f.rmdir()
    text = page(doc, root).read_text(encoding="utf-8")
    sections, raw = split(text)
    names, count = {}, {}
    for si, sec in enumerate(sections):
        names[si] = f"{(si + 1) * 10:03d}-{slug(sec[0])}"
    for si, ls, row in raw:
        count[si] = count.get(si, 0) + 1
        n = count[si] * 10
        if row:
            cell = ls[0].strip("|").split("|")[0]
            name = f"{n:03d}-{slug(cell)}.md"
        else:
            name = f"{n:03d}-text.md"
        d = base / names[si]
        d.mkdir(parents=True, exist_ok=True)
        (d / name).write_text("\n".join(ls) + "\n", encoding="utf-8")
    parts, bad = load(doc, root)
    assert not bad, bad
    assert render(parts) == text, f"docs/{doc}.md does not come back the same from its files"
    return len(parts)


# --- the check ----------------------------------------------------------------

def git(*args):
    r = subprocess.run(["git", *args], cwd=ROOT, capture_output=True, text=True, encoding="utf-8")
    return r.stdout if r.returncode == 0 else None


def base_ref(arg=None):
    """What a pull request is compared with: `--base`, else where HEAD left origin/dev."""
    if arg:
        return arg
    for ref in ("origin/dev",):
        mb = git("merge-base", "HEAD", ref)
        if mb:
            return mb.strip()
    return None


def check_pages(texts=None, base=None, strict=False, root=None):
    """Errors: each page is the one its files give, or (not `strict`) one the
    change does not touch. `texts` are the pages as the files give them."""
    bad, notes = [], []
    parts, errs = load("gaps", root)
    if not errs:
        only = None if strict or not base else changed_files(base)
        bad += state_errors(parts, only)
    for doc in DOCS:
        if texts and doc in texts:
            want = texts[doc]
        else:
            parts, errs = load(doc, root)
            bad += errs
            if errs:
                continue
            want = render(parts)
        have = page(doc, root).read_text(encoding="utf-8")
        if have == want:
            continue
        if strict:
            bad.append(f"docs/{doc}.md is not the page its files give: run `python3 tools/docparts.py write`")
            continue
        old = git("show", f"{base}:docs/{doc}.md") if base else None
        if base and old is None:
            notes.append(f"docs/{doc}.md: not found at {base}, not compared")
        elif old is not None and old != have:
            bad.append(f"docs/{doc}.md is written from docs/{doc}/ (tools/docparts.py): change the files there, not the page (it is written again when the changelog is gathered)")
        else:
            notes.append(f"docs/{doc}.md will change when next written from docs/{doc}/")
    return bad, notes


def main():
    args = sys.argv[1:]
    cmd = args[0] if args else "check"
    if cmd == "split":
        for doc in DOCS:
            print(f"docs/{doc}/: {write_split(doc, force='--force' in args)} files")
    elif cmd == "states":
        parts, bad = load("gaps")
        if bad:
            sys.exit("\n".join(bad))
        n = fill_states(parts)
        for p in parts:
            if p.row:
                (ROOT / "docs" / "gaps" / p.section / p.name).write_text(p.text(), encoding="utf-8")
        print(f"{n} gap rows given a first state line")
    elif cmd == "write":
        for doc in DOCS:
            parts, bad = load(doc)
            if bad:
                sys.exit("\n".join(bad))
            page(doc).write_text(render(parts), encoding="utf-8")
            print(f"docs/{doc}.md written from {len(parts)} files")
    elif cmd == "check":
        base = next((a.split("=", 1)[1] for a in args if a.startswith("--base=")), None)
        bad, notes = check_pages(base=base_ref(base), strict="--strict" in args)
        for n in notes:
            print(n)
        if bad:
            sys.exit("\n".join(bad))
        print("docs/gaps.md and docs/versions.md: files well formed")
    else:
        sys.exit(__doc__)


if __name__ == "__main__":
    main()

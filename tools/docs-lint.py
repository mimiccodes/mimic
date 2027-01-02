#!/usr/bin/env python3
"""Flag a user-visible change that comes without a tutorial or docs change.

A change is user-visible when it touches

* the command line: crates/mimic-cli/src/ (not its tests),
* the standard modules: runtime/*.mim,
* the syntax: the lexer, parser, glyph tables and desugaring of
  crates/mimic-syntax/src/,

and it is documented when it also touches docs/ (docs/tutorial/, docs/manual/,
docs/std.md, docs/cli.md, ...; not the generated or bookkeeping pages:
docs/gaps*, docs/versions*, docs/status/, docs/decisions.md). A pull
request that needs no docs (a refactor, an error message, a fix that keeps
documented behaviour) says `[no-docs]` in its title or body.

    tools/docs-lint.py [--base=REF]   # prints a warning for each; exits 0 (CI shows it as an annotation)
    tools/docs-lint.py --base=REF --fail   # exits 1 instead
"""
import os
import re
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
VISIBLE = [
    (re.compile(r"^crates/mimic-cli/src/"), "the command line"),
    (re.compile(r"^runtime/[^/]+\.mim$"), "a standard module"),
    (re.compile(r"^crates/mimic-syntax/src/(lexer|parser|glyphs|desugar|bits|alias|dims|format)\.rs$"), "the syntax"),
]
NOT_DOCS = re.compile(r"^docs/(gaps|versions|status)(/|\.md$)|^docs/decisions\.md$")


def kinds(files):
    return sorted({k for f in files for rx, k in VISIBLE if rx.match(f)})


def documented(files):
    return any(f.startswith("docs/") and not NOT_DOCS.match(f) for f in files)


def opted_out(text):
    return "[no-docs]" in (text or "")


def verdict(files, text=""):
    """A message when the change is user-visible, undocumented and not opted out."""
    k = kinds(files)
    if not k or documented(files) or opted_out(text):
        return None
    return (f"this change touches {', '.join(k)} but no page of docs/ (the tutorial in docs/tutorial/, "
            "the manual, std.md, cli.md, syntax.md): update the docs, or say `[no-docs]` in the pull request if none is needed")


def changed(base):
    r = subprocess.run(["git", "diff", "--name-only", f"{base}...HEAD"], cwd=ROOT, capture_output=True, text=True)
    if r.returncode:  # a shallow checkout has no merge base: compare the trees
        r = subprocess.run(["git", "diff", "--name-only", base, "HEAD"], cwd=ROOT, capture_output=True, text=True)
    if r.returncode:
        sys.exit(r.stderr)
    return [l for l in r.stdout.splitlines() if l]


def main():
    args = sys.argv[1:]
    base = next((a.split("=", 1)[1] for a in args if a.startswith("--base=")), "origin/dev")
    msg = verdict(changed(base), os.environ.get("PR_TITLE", "") + "\n" + os.environ.get("PR_BODY", ""))
    if msg:
        print(f"::warning title=docs::{msg}")
        sys.exit(1 if "--fail" in args else 0)
    print("docs: no user-visible change without docs")


if __name__ == "__main__":
    main()

# Changelog fragments

Each change a user can see adds one file here, named after its branch
(`perf-char-compare.md`): the section of **Unreleased** it belongs to on the
first line (Added, Changed or Fixed), then the entry as it should read in
[CHANGELOG.md](../CHANGELOG.md):

```
Changed
- `put` on a list of numbers reads the list's kind and length before its count, …
```

A fragment that belongs in several sections names each on a line of its own,
bare, with its entries under it (`Added`, entries, a blank line, `Fixed`,
entries). A section word anywhere else on a line (`Changed:`) is refused by
`--check`, so a block is never gathered under the wrong heading.

Changes merged one after another never touch the same lines this way.
`tools/changelog.py` gathers the fragments into CHANGELOG.md (before each
release, and in the release workflow); `tools/changelog.py --check` checks them.

## Gap and audit outcomes

[docs/gaps.md](../docs/gaps.md) and [docs/versions.md](../docs/versions.md)
are written from small files, one per row of their tables (a gap, a step, an
item of an audit) and one per stretch of text between them, in
[docs/gaps/](../docs/gaps) and [docs/versions/](../docs/versions):

```
docs/gaps/170-found-by-the-0-4-9-audit/
  010-text.md                                          the heading, the text, the table's header
  020-mimic-build-profile-makes-regex-21-39-slower.md   | `mimic build --profile` makes … | 0.4.10 |
  030-the-first-launch-of-any-new-executable-on.md      …
```

* A folder per heading, in the page's order; a file holding one line that
  starts with `|` is a row, any other file is text.
* Folders and files go in the order of the number their names start with,
  compared part by part, so a new row fits between two others without
  renaming them: `025-…` between `020-` and `030-`, `020.5-…` between `020-`
  and `021-`. The rest of the name only says what the file holds.

A change that closes, moves or adds a row edits that row's file (its last
cell, its status) or adds a file for it, and a new section is a new folder.
It does not edit `docs/gaps.md` or `docs/versions.md` themselves: those are
written from the files when the fragments are gathered (`tools/changelog.py`,
before each release) or by `python3 tools/docparts.py write` in a commit of
its own, so two pull requests never meet in them, and two that change
different rows never touch the same file. `tools/changelog.py --check` (and
CI) refuses a pull request that edits one of the pages to anything but what
the files give.

A fragment can still say it instead, after its entries, under a line `Gaps`
(or `Audit`); the row's file is then changed when the fragments are
gathered:

```
Fixed
- `{ s with last: [7, s.i * 2] }` no longer crashes when run.

Gaps
- set gaps | `{ s with last: [7, s.i * 2] }` crashing | ✅ fixed in 0.4.6 (#512)
- add gaps | Found by first users | A new thing a user met | open, 0.4.7
```

* `set <gaps|versions> | text | new last cell`: the text must be in exactly one
  table row of that file; the row's last cell (its status) becomes the new
  cell.
* `add <gaps|versions> | heading | cell | cell`: a row with those cells, as a
  new file, at the end of the first table under the heading that starts
  with those words.
* Cells are separated by ` | `, so a cell cannot hold one. A fragment with
  only these lines still starts with its section line.

`tools/changelog.py --check` fails when a line does not parse or a text finds
no row (or several), so a wrong line is found in the pull request.

## Current state of a gap row, the release summary, the status pages

* A gap row's last cell starts with a one-line state above its dated
  history: `**Now:** closed in 0.4.8.<br>2026-12-30: ...`. `tools/docparts.py
  check` asks it of each row a change adds or edits (of every row with
  `--strict`); a row a fragment sets or adds without one is given a first
  line from what the cell says, and `tools/docparts.py states` does it for
  every row that lacks one.
* A release's section of CHANGELOG.md starts with `### Summary`: exactly
  three bullets for users, one line each, and the details after it.
  `tools/changelog.py --check` refuses another size, and a version after
  0.4.9 without one (`--strict`: Unreleased with entries too).
* `docs/status/<step>.md`, one page for each step not yet released, is
  written by `tools/status.py` (from the step's row, the gap rows that name
  it and the entries that name it) when the changelog is gathered; do not
  edit it.
* `tools/docs-lint.py` warns on a pull request that changes the command
  line, a standard module or the syntax without changing a page of `docs/`;
  `[no-docs]` in the title or body says none is needed.
* `tools/release.py X.Y.Z` checks a release is ready, and with `--go` tags it
  and watches the release workflow to the published files; a fix merged
  into `dev` is ported to the newest open `release/*` branch by a pull
  request (`.github/workflows/port-fix.yml`; `[no-port]` in its title
  keeps it out).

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

A change that closes, moves or adds a row of [docs/gaps.md](../docs/gaps.md)
or [docs/versions.md](../docs/versions.md) says so in its fragment, after its
entries, under a line `Gaps` (or `Audit`), and does not edit those tables
itself: two pull requests then never meet in a row, and the tables are written
once per release, by the same `tools/changelog.py` that writes CHANGELOG.md.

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
* `add <gaps|versions> | heading | cell | cell`: a row with those cells at the
  end of the first table under the heading that starts with those words.
* Cells are separated by ` | `, so a cell cannot hold one. A fragment with
  only these lines still starts with its section line.

`tools/changelog.py --check` fails when a line does not parse or a text finds
no row (or several), so a wrong line is found in the pull request.

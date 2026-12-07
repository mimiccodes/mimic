# Changelog fragments

Each change a user can see adds one file here, named after its branch
(`perf-char-compare.md`): the section of **Unreleased** it belongs to on the
first line (Added, Changed or Fixed), then the entry as it should read in
[CHANGELOG.md](../CHANGELOG.md):

```
Changed
- `put` on a list of numbers reads the list's kind and length before its count, …
```

Changes merged one after another never touch the same lines this way.
`tools/changelog.py` gathers the fragments into CHANGELOG.md (before each
release, and in the release workflow); `tools/changelog.py --check` checks them.

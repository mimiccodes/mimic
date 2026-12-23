Changed
- A pull request records the gap and audit rows it closes, moves or adds in a `Gaps` block of its `changes/` fragment instead of editing `docs/gaps.md` and `docs/versions.md`; `tools/changelog.py` writes the tables when it gathers the fragments, so two pull requests no longer conflict there.
- CI builds once per system and runs the golden tests in four parallel jobs (the old-path run and the native Windows programs in three), so a pull request's checks finish faster.
- A fixture build that gives no output is said with the program's name and the compiler's messages, and is tried once more, instead of failing with a decoding error.

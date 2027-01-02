#!/usr/bin/env python3
"""Tests of tools/changelog.py and tools/docparts.py, on a copy of their
inputs in a temporary folder (run by CI's lint job beside
`changelog.py --check`):

    python3 tools/test_changelog.py
"""
import importlib.util
import sys
import tempfile
import unittest
from pathlib import Path

sys.dont_write_bytecode = True
HERE = Path(__file__).resolve().parent
spec = importlib.util.spec_from_file_location("changelog", HERE / "changelog.py")
changelog = importlib.util.module_from_spec(spec)
spec.loader.exec_module(changelog)
docparts = changelog.docparts

GAPS = """# Gaps

Text before the table.

| Gap | Where | Status |
|---|---|---|
| Slow maps | runtime | open, 0.4.9 |
| Big executables | linker | open, 0.4.10 |

Text after it.

## Closed

| Gap | Where | Status |
|---|---|---|
| Old thing | cli | ✅ 0.4.1 |
"""

VERSIONS = """# Versions

| Step | Done when |
|---|---|
| 0.4.9 | open |
"""


class Fragments(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        root = Path(self.tmp.name)
        (root / "docs").mkdir()
        (root / "changes").mkdir()
        (root / "docs" / "gaps.md").write_text(GAPS, encoding="utf-8")
        (root / "docs" / "versions.md").write_text(VERSIONS, encoding="utf-8")
        for doc in docparts.DOCS:
            docparts.write_split(doc, root)
        self.saved = changelog.ROOT, changelog.CHANGES
        changelog.ROOT, changelog.CHANGES = root, root / "changes"
        self.root = root

    def tearDown(self):
        changelog.ROOT, changelog.CHANGES = self.saved
        self.tmp.cleanup()

    def fragment(self, name, gaps):
        (self.root / "changes" / name).write_text("Fixed\n- Something.\n\nGaps\n" + "".join(f"- {g}\n" for g in gaps), encoding="utf-8")

    def check(self):
        frags, bad = changelog.fragments()
        self.assertEqual(bad, [])
        parts, bad = changelog.tables(frags)
        return {f: docparts.render(ps) for f, ps in parts.items()}, bad

    def test_different_rows(self):
        self.fragment("a.md", ["set gaps | Slow maps | ✅ 0.4.9 (a)"])
        self.fragment("b.md", ["set gaps | Big executables | part done (b)"])
        texts, bad = self.check()
        self.assertEqual(bad, [])
        self.assertIn("| Slow maps | runtime | **Now:** closed in 0.4.9.<br>✅ 0.4.9 (a) |", texts["gaps"])
        self.assertIn("| Big executables | linker | **Now:** not marked closed: part done.<br>part done (b) |", texts["gaps"])

    def test_two_fragments_one_row(self):
        self.fragment("a.md", ["set gaps | Slow maps | ✅ 0.4.9 (a)"])
        # (found by another part of the same row)
        self.fragment("b.md", ["set gaps | runtime | part done (b)"])
        _, bad = self.check()
        self.assertEqual(len(bad), 1, bad)
        self.assertIn("changes/b.md", bad[0])
        self.assertIn("changes/a.md", bad[0])
        self.assertIn("same row", bad[0])

    def test_one_fragment_twice(self):
        # a fragment may say a row's status in steps of its own
        self.fragment("a.md", ["set gaps | Slow maps | part done (a)", "set gaps | Slow maps | ✅ 0.4.9 (a)"])
        texts, bad = self.check()
        self.assertEqual(bad, [])
        self.assertIn("| Slow maps | runtime | **Now:** closed in 0.4.9.<br>✅ 0.4.9 (a) |", texts["gaps"])

    def test_versions_row(self):
        self.fragment("a.md", ["set versions | 0.4.9 | met (a)"])
        self.fragment("b.md", ["set versions | 0.4.9 | met (b)"])
        _, bad = self.check()
        self.assertEqual(len(bad), 1, bad)

    def test_add_then_set_elsewhere(self):
        self.fragment("a.md", ["add gaps | Gaps | New gap | cli | open, 0.4.9"])
        self.fragment("b.md", ["set gaps | Slow maps | ✅ 0.4.9 (b)"])
        texts, bad = self.check()
        self.assertEqual(bad, [])
        self.assertIn("| New gap | cli | **Now:** not marked closed, assigned to 0.4.9.<br>open, 0.4.9 |", texts["gaps"])

    def test_add_between_tables(self):
        # a row added to the first table goes after its last row, before the text after it
        self.fragment("a.md", ["add gaps | Gaps | New gap | cli | open, 0.4.9"])
        frags, _ = changelog.fragments()
        parts, bad = changelog.tables(frags)
        self.assertEqual(bad, [])
        changelog.write_docs(parts)
        page = (self.root / "docs" / "gaps.md").read_text(encoding="utf-8")
        self.assertIn("| Big executables | linker | open, 0.4.10 |\n| New gap | cli | **Now:** not marked closed, assigned to 0.4.9.<br>open, 0.4.9 |\n\nText after it.", page)
        loaded, bad = docparts.load("gaps", self.root)
        self.assertEqual(bad, [])
        self.assertEqual(docparts.render(loaded), page)


class Summary(unittest.TestCase):
    TEXT = "# Changelog\n\n## Unreleased\n\n### Added\n- a\n\n## 0.4.10 - x\n\n### Summary\n- a\n- b\n- c\n\n### Added\n- d\n\n## 0.4.9 - y\n\n### Added\n- e\n"

    def test_good(self):
        self.assertEqual(changelog.check_summary(self.TEXT), [])

    def test_unreleased_strict(self):
        self.assertEqual(len(changelog.check_summary(self.TEXT, strict=True)), 1)

    def test_four_bullets(self):
        bad = changelog.check_summary(self.TEXT.replace("- c\n", "- c\n- d\n"))
        self.assertEqual(len(bad), 1)
        self.assertIn("0.4.10", bad[0])

    def test_version_without_summary(self):
        bad = changelog.check_summary(self.TEXT.replace("### Summary\n- a\n- b\n- c\n\n", ""))
        self.assertEqual(len(bad), 1)


class DocsLint(unittest.TestCase):
    def setUp(self):
        sp = importlib.util.spec_from_file_location("docs_lint", HERE / "docs-lint.py")
        self.lint = importlib.util.module_from_spec(sp)
        sp.loader.exec_module(self.lint)

    def test_flags(self):
        self.assertIsNotNone(self.lint.verdict(["crates/mimic-cli/src/main.rs"]))
        self.assertIsNotNone(self.lint.verdict(["runtime/math.mim", "docs/gaps/x/y.md"]))

    def test_documented_or_opted_out(self):
        self.assertIsNone(self.lint.verdict(["crates/mimic-cli/src/main.rs", "docs/tutorial/01-getting-started.md"]))
        self.assertIsNone(self.lint.verdict(["crates/mimic-syntax/src/parser.rs"], "a refactor [no-docs]"))

    def test_invisible(self):
        self.assertIsNone(self.lint.verdict(["crates/mimic-codegen/src/lib.rs", "crates/mimic-cli/tests/a.rs"]))


class States(unittest.TestCase):
    def test_derive(self):
        self.assertEqual(docparts.derive_state("✅ 0.4.8: done"), "closed in 0.4.8")
        self.assertEqual(docparts.derive_state("0.4.10 (x)"), "not marked closed, assigned to 0.4.10")

    def test_errors(self):
        p = docparts.Part("s", "010-a.md", ["| a | b |"])
        head = docparts.Part("s", "005-text.md", ["## H", "", "| Gap | Today |", "|---|---|"])
        self.assertEqual(len(docparts.state_errors([head, p])), 1)
        docparts.fill_states([head, p])
        self.assertEqual(docparts.state_errors([head, p]), [])
        self.assertTrue(p.lines[0].startswith("| a | **Now:** "))


class Parts(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.root = Path(self.tmp.name)
        (self.root / "docs").mkdir()
        (self.root / "docs" / "gaps.md").write_text(GAPS, encoding="utf-8")
        docparts.write_split("gaps", self.root)
        self.dir = self.root / "docs" / "gaps"

    def tearDown(self):
        self.tmp.cleanup()

    def test_round_trip(self):
        parts, bad = docparts.load("gaps", self.root)
        self.assertEqual(bad, [])
        self.assertEqual(docparts.render(parts), GAPS)
        self.assertEqual(sum(p.row for p in parts), 3)

    def test_new_row_file(self):
        # a pull request adds a row as a file of its own, numbered between two others
        sec = sorted(self.dir.iterdir())[0]
        (sec / "025-new-gap.md").write_text("| New gap | cli | open |\n", encoding="utf-8")
        parts, bad = docparts.load("gaps", self.root)
        self.assertEqual(bad, [])
        self.assertIn("| Slow maps | runtime | open, 0.4.9 |\n| New gap | cli | open |\n| Big", docparts.render(parts))

    def test_two_rows_in_one_file(self):
        sec = sorted(self.dir.iterdir())[0]
        (sec / "025-new-gap.md").write_text("| a | b | c |\n| d | e | f |\n", encoding="utf-8")
        _, bad = docparts.load("gaps", self.root)
        self.assertIn("025-new-gap.md: a row's file holds that one line", bad[0])

    def test_between(self):
        for a, b in [((230,), (240,)), ((230,), (231,)), ((230,), (230, 5)), ((230,), None)]:
            c = docparts.between(a, b)
            self.assertTrue(a < c and (b is None or c < b), (a, b, c))


if __name__ == "__main__":
    unittest.main()

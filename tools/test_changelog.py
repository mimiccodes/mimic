#!/usr/bin/env python3
"""Tests of tools/changelog.py, on a copy of its inputs in a temporary
folder (run by CI's lint job beside `changelog.py --check`):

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

GAPS = """# Gaps

| Gap | Where | Status |
|---|---|---|
| Slow maps | runtime | open, 0.4.9 |
| Big executables | linker | open, 0.4.10 |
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
        return changelog.tables(frags)

    def test_different_rows(self):
        self.fragment("a.md", ["set gaps | Slow maps | ✅ 0.4.9 (a)"])
        self.fragment("b.md", ["set gaps | Big executables | part done (b)"])
        texts, bad = self.check()
        self.assertEqual(bad, [])
        self.assertIn("| Slow maps | runtime | ✅ 0.4.9 (a) |", texts["gaps"])
        self.assertIn("| Big executables | linker | part done (b) |", texts["gaps"])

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
        self.assertIn("| Slow maps | runtime | ✅ 0.4.9 (a) |", texts["gaps"])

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
        self.assertIn("| New gap | cli | open, 0.4.9 |", texts["gaps"])


if __name__ == "__main__":
    unittest.main()

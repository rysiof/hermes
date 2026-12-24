"""`ci/mutation_test.py --check-text`: an entry whose text to replace has left its file, or whose file has gone,
is found, and one that's still there isn't. And only a test that failed says that a mutation was caught."""

import os
import tempfile
import unittest

import mutation_test


class CheckText(unittest.TestCase):
    def test_stale_entries_are_found_and_live_ones_are_not(self):
        with tempfile.TemporaryDirectory() as scratch:
            path = os.path.join(scratch, "source.rs")
            with open(path, "w") as f:
                f.write("fn guard() {\n    check();\n}\n")
            gone = os.path.join(scratch, "gone.rs")
            entries = [
                ("live", path, "    check();\n", "", "//x:y"),
                ("moved", path, "    checked();\n", "", "//x:y"),
                ("deleted", gone, "anything", "", "//x:y"),
            ]
            stale = mutation_test.stale_entries(entries)
        self.assertEqual(len(stale), 2)
        self.assertTrue(stale[0].startswith("moved:"))
        self.assertTrue(stale[1].startswith("deleted:"))


class Verdict(unittest.TestCase):
    def test_only_a_failed_test_is_a_catch(self):
        self.assertEqual(mutation_test.verdict(3, "//x:y FAILED in 1.0s"), "ok")
        self.assertEqual(mutation_test.verdict(0, "//x:y PASSED in 1.0s"), "SURVIVED")
        self.assertIn("build", mutation_test.verdict(1, "//x:y FAILED TO BUILD"))
        # A target that was never there, or was renamed, would otherwise pass for a test that failed.
        self.assertIn("exited with 1", mutation_test.verdict(1, "ERROR: no such target '//x:y'"))


if __name__ == "__main__":
    unittest.main()

"""`ci/mutation_test.py --check-text`: an entry whose text to replace has left its file, or whose file has gone,
is found, and one that's still there isn't."""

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


if __name__ == "__main__":
    unittest.main()

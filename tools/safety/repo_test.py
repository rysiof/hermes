"""The safety checks on this tree: the trace matrix and its failure modes, the unsafe budget, and the manual.

The workspace is found through the link from this test's data back to `docs/safety`, as the tests and BUILD
files the checks read can't all be declared as inputs (see BUILD.bazel).
"""

import os
import pathlib
import sys
import unittest

import manual_check
import traceability
import unsafe_audit


def workspace():
    runfiles = pathlib.Path(os.environ.get("TEST_SRCDIR", ".")) / os.environ.get("TEST_WORKSPACE", "_main")
    data = runfiles / traceability.REQUIREMENTS_DIR
    for path in sorted(data.glob("*.toml")):
        return traceability.find_root(path.resolve().parent)
    raise SystemExit(f"no requirements in {data}")


class Repo(unittest.TestCase):
    root = None

    @classmethod
    def setUpClass(cls):
        cls.root = workspace()

    def test_trace_and_fmea(self):
        outputs = os.environ.get("TEST_UNDECLARED_OUTPUTS_DIR")
        argv = ["--root", str(self.root), "--check-matrix", str(self.root / traceability.MATRIX_FILE)]
        if outputs:
            argv += ["--out", str(pathlib.Path(outputs) / "TRACE_MATRIX.md")]
        self.assertEqual(traceability.main(argv), 0, "see the problems above")

    def test_the_manual_agrees_with_the_tree(self):
        self.assertEqual(manual_check.check(self.root), [])

    def test_unsafe_budget(self):
        self.assertEqual(unsafe_audit.main(["--root", str(self.root)]), 0, "see the problems above")


if __name__ == "__main__":
    sys.exit(unittest.main())

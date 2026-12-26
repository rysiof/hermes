"""That what's pinned in requirements.txt is wheels alone: each hash there is of a file that MODULE.bazel.lock names, as
rules_python found it on PyPI, and that's a wheel. A source archive's would let one be built with what the host has."""

import re
import sys
import unittest

REQUIREMENTS, LOCK = sys.argv.pop(1), sys.argv.pop(1)


class WheelsTest(unittest.TestCase):
    def test_every_hash_is_a_wheels(self):
        with open(LOCK, encoding="utf-8") as lock:
            files = {digest: url for url, digest in re.findall(r'"(https://[^"]+)": "sha256:([0-9a-f]{64})"', lock.read())}
        with open(REQUIREMENTS, encoding="utf-8") as requirements:
            pinned = re.findall(r"--hash=sha256:([0-9a-f]{64})", requirements.read())
        self.assertGreater(len(pinned), 100)
        for digest in pinned:
            self.assertRegex(files.get(digest, "a file MODULE.bazel.lock hasn't got"), r"\.whl$", digest)


if __name__ == "__main__":
    unittest.main()

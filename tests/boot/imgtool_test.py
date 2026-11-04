"""image_sign against MCUboot's imgtool, which is another implementation of the same format, in Python on the
host's OpenSSL: for real images, the two have to make the same bytes, and each has to accept what the other
signed and refuse it changed.

imgtool isn't in this repository's Python. It's found where pip put it for the host's own Python, or at
HERMES_IMGTOOL_PATH, and run by the host's python3, which needs `cryptography`, `click` and `intelhex` as
imgtool does. Without it this test fails, saying so, rather than passing having checked nothing.

    usage: imgtool_test.py <image_sign> <dev key> <image.elf, or a hermes_image's script>...
"""

import glob
import os
import subprocess
import sys
import tempfile
import unittest

IMAGE_SIGN, KEY, *IMAGES = sys.argv[1:]
# A hermes_image runs as its script; the ELF file is beside it.
ELVES = [path[: -len(".sh")] + ".elf" if path.endswith(".sh") else path for path in IMAGES]
SLOT = 0x400000


def find_imgtool():
    candidates = [os.environ.get("HERMES_IMGTOOL_PATH", "")]
    candidates += sorted(glob.glob("/home/*/.local/lib/python3*/site-packages"))
    candidates += sorted(glob.glob("/usr/lib*/python3*/site-packages")) + sorted(glob.glob("/usr/local/lib*/python3*/site-packages"))
    for path in candidates:
        if path and os.path.exists(os.path.join(path, "imgtool", "image.py")):
            return path
    return None


IMGTOOL_PATH = find_imgtool()


def imgtool(*args, check=True):
    environment = dict(os.environ, PYTHONPATH=IMGTOOL_PATH)
    result = subprocess.run(
        ["/usr/bin/python3", "-m", "imgtool.main", *args], env=environment, capture_output=True, text=True
    )
    if check and result.returncode != 0:
        raise AssertionError(f"imgtool {' '.join(args)}: {result.stdout}{result.stderr}")
    return result


def image_sign(*args, check=True):
    result = subprocess.run([IMAGE_SIGN, *args], capture_output=True, text=True)
    if check and result.returncode != 0:
        raise AssertionError(f"image_sign {' '.join(args)}: {result.stderr}")
    return result


class AgainstImgtool(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        if IMGTOOL_PATH is None:
            raise AssertionError("MCUboot's imgtool isn't installed for the host's python3: pip install --user imgtool")
        cls.directory = tempfile.mkdtemp()
        cls.private = os.path.join(cls.directory, "key.pem")
        cls.public = os.path.join(cls.directory, "key.pub.pem")
        image_sign("pem", KEY, cls.private, cls.public)
        cls.public_hex = image_sign("public-key", KEY).stdout.strip()
        print("imgtool", imgtool("version").stdout.strip(), "from", IMGTOOL_PATH)

    def path(self, name):
        return os.path.join(self.directory, name)

    def both(self, elf, ours_args, theirs_args, name):
        """The same image signed by each, from the same ELF file."""
        raw = self.path(name + ".raw")
        load = image_sign("raw", elf, raw).stdout.strip()
        ours = self.path(name + ".ours")
        theirs = self.path(name + ".theirs")
        image_sign("sign", "--key", KEY, *ours_args, elf, ours)
        imgtool(
            "sign", "--key", self.private, "--header-size", "32", "--pad-header", "--load-addr", load,
            "--slot-size", hex(SLOT), *theirs_args, raw, theirs,
        )
        with open(ours, "rb") as a, open(theirs, "rb") as b:
            return ours, theirs, a.read(), b.read()

    def test_the_same_bytes(self):
        for elf in ELVES:
            for ours_args, theirs_args in [
                (["--version", "1.2.3+4"], ["--version", "1.2.3+4"]),
                (["--version", "0.9.0", "--security-counter", "7"], ["--version", "0.9.0", "--security-counter", "7"]),
                (["--version", "2.0.0", "--pad", hex(SLOT)], ["--version", "2.0.0", "--pad"]),
                (["--version", "2.0.1", "--pad", hex(SLOT), "--confirm"], ["--version", "2.0.1", "--pad", "--confirm"]),
            ]:
                with self.subTest(elf=os.path.basename(elf), args=ours_args):
                    _, _, ours, theirs = self.both(elf, ours_args, theirs_args, "same")
                    self.assertEqual(len(ours), len(theirs))
                    self.assertEqual(ours, theirs)

    def test_each_verifies_the_other(self):
        for elf in ELVES:
            ours, theirs, _, _ = self.both(elf, ["--version", "3.1.4"], ["--version", "3.1.4"], "verify")
            said = imgtool("verify", "-k", self.public, ours).stdout
            self.assertIn("Image was correctly validated", said)
            self.assertIn("Image version: 3.1.4", said)
            said = image_sign("verify", self.public_hex, theirs).stdout
            self.assertIn("3.1.4 signed by the key", said)

    def test_each_refuses_the_other_changed(self):
        elf = ELVES[0]
        ours, theirs, ours_bytes, theirs_bytes = self.both(elf, ["--version", "1.0.0"], ["--version", "1.0.0"], "changed")
        # Header, image, signature. (imgtool's verify doesn't look at KEYHASH, which image_sign does.)
        for at in (0x10, 0x20, 0x100, len(ours_bytes) - 60, len(ours_bytes) - 1):
            changed = bytearray(ours_bytes)
            changed[at] ^= 0x04
            path = self.path("changed.bin")
            with open(path, "wb") as f:
                f.write(changed)
            self.assertNotEqual(imgtool("verify", "-k", self.public, path, check=False).returncode, 0, f"imgtool took a change at {at:#x}")
            changed = bytearray(theirs_bytes)
            changed[at] ^= 0x04
            with open(path, "wb") as f:
                f.write(changed)
            self.assertNotEqual(image_sign("verify", self.public_hex, path, check=False).returncode, 0, f"image_sign took a change at {at:#x}")

    def test_another_key_is_refused_both_ways(self):
        other = self.path("other.pem")
        imgtool("keygen", "-k", other, "-t", "ed25519")
        raw = self.path("other.raw")
        load = image_sign("raw", ELVES[0], raw).stdout.strip()
        theirs = self.path("other.bin")
        imgtool("sign", "--key", other, "--version", "1.0.0", "--header-size", "32", "--pad-header", "--load-addr", load, "--slot-size", hex(SLOT), raw, theirs)
        refused = image_sign("verify", self.public_hex, theirs, check=False)
        self.assertNotEqual(refused.returncode, 0)
        self.assertIn("UnknownKey", refused.stderr)
        ours, *_ = self.both(ELVES[0], ["--version", "1.0.0"], ["--version", "1.0.0"], "mine")
        self.assertNotEqual(imgtool("verify", "-k", other, ours, check=False).returncode, 0)


if __name__ == "__main__":
    unittest.main(argv=sys.argv[:1])

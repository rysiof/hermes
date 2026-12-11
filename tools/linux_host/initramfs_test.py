"""The initramfs's archive, read back as the kernel reads a "newc" cpio, and its modules' order."""

import gzip
import os
import tempfile
import unittest

import initramfs


def entries(data):
    """Each entry's name, mode and contents, as the kernel's unpacker reads them."""
    at = 0
    found = {}
    while True:
        assert data[at : at + 6] == b"070701", at
        fields = [int(data[at + 6 + 8 * i : at + 14 + 8 * i], 16) for i in range(13)]
        mode, size, name_size = fields[1], fields[6], fields[11]
        at += 110
        name = data[at : at + name_size - 1].decode()
        at += name_size
        at += -at % 4
        contents = data[at : at + size]
        at += size
        at += -at % 4
        if name == "TRAILER!!!":
            return found
        found[name] = (mode, contents)


class ArchiveTest(unittest.TestCase):
    def test_files_and_their_directories_are_read_back(self):
        archive = initramfs.Archive()
        archive.file("usr/lib/modules/a.ko", b"abc", 0o644)
        archive.file("init", b"#!/bin/sh\n", 0o755)
        found = entries(archive.bytes())
        self.assertEqual(found["usr/lib/modules/a.ko"], (0o100644, b"abc"))
        self.assertEqual(found["init"][0], 0o100755)
        self.assertEqual(found["usr"][0], 0o040755)
        self.assertEqual(found["usr/lib/modules"][0], 0o040755)

    def test_a_program_comes_with_its_libraries(self):
        archive = initramfs.Archive()
        archive.program("cat")
        names = set(entries(archive.bytes()))
        self.assertTrue(any(name.endswith("cat") for name in names))
        self.assertTrue(any("libc.so" in name for name in names), names)

    @unittest.skipUnless(os.path.exists(f"/lib/modules/{os.uname().release}/modules.dep"), "no modules here")
    def test_modules_come_after_what_they_depend_on(self):
        order = [os.path.basename(path).split(".ko")[0] for path in initramfs.module_order(["cdc_ncm"])]
        self.assertEqual(order[-1], "cdc_ncm")
        self.assertLess(order.index("usbnet"), order.index("cdc_ether"))
        self.assertLess(order.index("cdc_ether"), order.index("cdc_ncm"))
        with self.assertRaises(initramfs.Missing):
            initramfs.module_order(["no_such_module"])

    def test_the_image_is_gzipped(self):
        with tempfile.TemporaryDirectory() as directory:
            script = os.path.join(directory, "init")
            with open(script, "w") as out:
                out.write("#!/usr/bin/bash\n")
            output = os.path.join(directory, "image.gz")
            initramfs.build(script, ["cat"], [], output)
            with open(output, "rb") as image:
                found = entries(gzip.decompress(image.read()))
            self.assertEqual(found["init"], (0o100755, b"#!/usr/bin/bash\n"))
            self.assertEqual(found["modules"][1], b"\n")


if __name__ == "__main__":
    unittest.main()

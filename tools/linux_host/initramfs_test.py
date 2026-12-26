"""The initramfs's archive, read back as the kernel reads a "newc" cpio, and its modules' order."""

import contextlib
import gzip
import io
import os
import sys
import tempfile
import unittest
from unittest import mock

import host_tools
import initramfs
import linux_host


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

    @unittest.skipUnless(
        host_tools.refused() or os.path.exists(f"/lib/modules/{initramfs.release()}/modules.dep"), "no modules here"
    )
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


class ReleaseTest(unittest.TestCase):
    def test_the_newest_kernel_there_is_where_the_running_ones_not_installed(self):
        with tempfile.TemporaryDirectory() as directory:
            self.assertEqual(initramfs.release(directory), os.uname().release)
            for version in ("6.9.12-200.fc43.x86_64", "6.10.2-200.fc43.x86_64", "6.11.0-headers-alone"):
                os.mkdir(os.path.join(directory, version))
                if "headers" not in version:
                    with open(os.path.join(directory, version, "vmlinuz"), "w"):
                        pass
            self.assertEqual(initramfs.release(directory), "6.10.2-200.fc43.x86_64")
            os.mkdir(os.path.join(directory, os.uname().release))
            with open(os.path.join(directory, os.uname().release, "vmlinuz"), "w"):
                pass
            self.assertEqual(initramfs.release(directory), os.uname().release)


class SkipTest(unittest.TestCase):
    def without_a_kernel(self, no_skip):
        """How linux_host.py ends where there's none, and what it says."""
        with tempfile.TemporaryDirectory() as directory:
            script = os.path.join(directory, "init")
            with open(script, "w") as out:
                out.write("#!/usr/bin/bash\n")
            saved = initramfs.release
            initramfs.release = lambda: "0.0.0-not-installed"
            argv = sys.argv
            sys.argv = ["linux_host.py", "--device", "/nonexistent", "--init", script, "--module", "usbnet"]
            output = io.StringIO()
            try:
                with contextlib.redirect_stdout(output), mock.patch.dict(os.environ, HERMES_NO_SKIP=no_skip):
                    status = linux_host.main()
            finally:
                initramfs.release = saved
                sys.argv = argv
        return status, output.getvalue()

    def test_a_host_without_the_kernel_is_skipped_not_failed(self):
        for no_skip in ("", "0"):
            status, said = self.without_a_kernel(no_skip)
            self.assertEqual(status, 0)
            self.assertIn("SKIP: no kernel to boot", said)

    def test_unless_the_run_refuses_that(self):
        status, said = self.without_a_kernel("1")
        self.assertEqual(status, 1)
        self.assertIn("FAIL: no kernel to boot", said)
        self.assertNotIn("SKIP: ", said)

    def test_a_module_that_will_not_build_is_a_skip_with_why(self):
        with tempfile.TemporaryDirectory() as directory:
            source = os.path.join(directory, "broken.c")
            with open(source, "w") as out:
                out.write("this is not C\n")
            with self.assertRaises(initramfs.Missing):
                initramfs.build_module("broken", source, directory, version="0.0.0-not-installed")


if __name__ == "__main__":
    unittest.main()

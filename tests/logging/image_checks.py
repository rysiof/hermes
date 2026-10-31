"""What can only be seen from outside an image: that disabled calls are gone, that format strings
really are out of what gets loaded, and what leaving them out saves. It prints what it measures:

    bazel test //tests/logging:image_checks --test_output=all
"""

import glob
import os
import sys
import unittest

import log_decode as ld

BOARDS = []


def image(name):
    # Each is built per board by its own rule, so the runfiles tree has them by name.
    root = os.environ["TEST_SRCDIR"]
    found = glob.glob(os.path.join(root, "**", "tests", "logging", name + ".elf"), recursive=True)
    if len(found) != 1:
        raise AssertionError(f"{name}: found {found}")
    with open(found[0], "rb") as f:
        return f.read()


class CompiledOut(unittest.TestCase):
    def test_calls_above_the_maximum_are_gone(self):
        for board in BOARDS + ["native_sim"]:
            string = image(f"level_string_{board}")
            self.assertNotIn(b"COMPILED-OUT-", string, f"string on {board}")
            self.assertIn(b"KEPT-ERROR-MARKER", ld.loaded_bytes(string), f"string on {board}")
            binary = image(f"level_binary_{board}")
            self.assertNotIn(b"COMPILED-OUT-", binary, f"binary on {board}")
            formats = [site.format for site in ld.load_dictionary_bytes(binary).sites.values()]
            self.assertTrue(any("KEPT-WARN-MARKER" in f for f in formats), f"binary on {board}")
            self.assertFalse(any("COMPILED-OUT" in f for f in formats), f"binary on {board}")


class FormatStringsLeaveTheImage(unittest.TestCase):
    def test_format_strings_are_in_the_dictionary_and_not_in_memory(self):
        for board in BOARDS:
            binary = image(f"size_binary_{board}")
            sites = ld.load_dictionary_bytes(binary).sites
            mine = [s for s in sites.values() if s.module == "size_many"]
            self.assertEqual(len(mine), 240, board)
            loaded = ld.loaded_bytes(binary)
            for site in mine:
                self.assertNotIn(site.format.encode(), loaded, f"{board}: {site.format!r}")
                self.assertIn(site.format.encode(), binary, board)

    def test_those_same_strings_are_in_memory_otherwise(self):
        for board in BOARDS:
            sites = ld.load_dictionary_bytes(image(f"size_binary_{board}")).sites
            mine = [s for s in sites.values() if s.module == "size_many"]
            loaded = ld.loaded_bytes(image(f"size_string_{board}"))
            # Pieces between placeholders are what a string-mode image holds.
            piece = next(s.format.split("{")[0] for s in mine if len(s.format.split("{")[0]) > 12)
            self.assertIn(piece.encode(), loaded, board)

    def test_dictionary_section_takes_no_memory(self):
        for board in BOARDS:
            data = image(f"size_binary_{board}")
            section = ld.elf_sections(data)[ld.DICT_SECTION]
            self.assertGreater(len(section), 1000, board)
            self.assertNotIn(section[:200], ld.loaded_bytes(data), board)


class Measured(unittest.TestCase):
    def test_binary_logging_makes_the_image_smaller(self):
        print()
        print("240 log calls. Bytes of the image that are used, without padding to pages:")
        print(f"{'board':16} {'no logging':>11} {'string':>9} {'binary':>9} {'saved':>7} {'of added':>9} {'strings':>8} {'pages':>18}")
        for board in BOARDS:
            none = ld.used_size(image(f"size_none_{board}"))
            string_image, binary_image = image(f"size_string_{board}"), image(f"size_binary_{board}")
            string, binary = ld.used_size(string_image), ld.used_size(binary_image)
            sites = ld.load_dictionary_bytes(binary_image).sites.values()
            strings = sum(len(s.format) for s in sites if s.module == "size_many")
            pages = f"{ld.image_size(string_image)[0]} > {ld.image_size(binary_image)[0]}"
            saved = string - binary
            added = string - none
            print(f"{board:16} {none:11} {string:9} {binary:9} {saved:7} {100 * saved // added:8}% {strings:8} {pages:>18}")
            # The strings have to have gone from read-only data, where they'd be. That's measured
            # there alone, as the compiler's choices can move code size by as much as they're worth.
            def rodata(data):
                return len(ld.elf_sections(data)[".rodata"].rstrip(b"\0"))

            self.assertGreater((rodata(string_image) - rodata(binary_image)) * 10, strings * 9, board)
            self.assertLess(binary, string, board)
            self.assertLess(none, binary, board)
            self.assertLess(ld.image_size(binary_image)[0], ld.image_size(string_image)[0], board)


if __name__ == "__main__":
    args = [a for a in sys.argv[1:] if a.startswith("--board=")]
    BOARDS.extend(a.split("=", 1)[1] for a in args)
    sys.argv = [sys.argv[0]] + [a for a in sys.argv[1:] if a not in args]
    unittest.main(verbosity=2)

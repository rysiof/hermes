"""Hermes' own Kconfig tree: options that would build on a board, and be wrong there, are refused."""

import os
import tempfile
import unittest

import kconfiggen


class TreeTest(unittest.TestCase):
    def setUp(self):
        scratch = tempfile.TemporaryDirectory()
        self.addCleanup(scratch.cleanup)
        self.conf = os.path.join(scratch.name, "prj.conf")
        # What a devicetree would add, which none of this is about.
        dts = os.path.join(scratch.name, "Kconfig.dts")
        open(dts, "w").close()
        os.environ["HERMES_KCONFIG_DTS"] = dts
        os.environ["srctree"] = "."

    def resolve(self, board, conf):
        with open(self.conf, "w") as f:
            f.write(conf)
        return kconfiggen.resolve("Kconfig", [f"boards/{board}/defconfig", self.conf])

    def test_constructors_are_not_run_a_second_time_on_the_host(self):
        for option in ("STATIC_INIT_GNU", "CPP"):
            with self.subTest(option):
                conf = f"CONFIG_{option}=y\n"
                self.assertEqual(self.resolve("qemu_riscv64", conf).syms["STATIC_INIT_GNU"].str_value, "y")
                with self.assertRaisesRegex(kconfiggen.ConfigError, f"CONFIG_{option}=y did not take effect.*ARCH_POSIX"):
                    self.resolve("native_sim", conf)


if __name__ == "__main__":
    unittest.main()

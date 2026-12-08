import os
import pathlib
import tempfile
import unittest

import kconfiggen

TREE = """\
config BASE
	bool "base"
	default y

config GATED
	bool "gated"
	depends on BASE

config OFF_DEP
	bool "off"

config NEEDS_OFF
	bool "needs off"
	depends on OFF_DEP

config COUNT
	int "count"
	default 4

config ADDR
	hex "addr"
	default 0x1000

config NAME
	string "name"
	default "he\\"llo"
"""


class KconfigTest(unittest.TestCase):
    def setUp(self):
        self.dir = tempfile.TemporaryDirectory()
        self.addCleanup(self.dir.cleanup)
        self.root = pathlib.Path(self.dir.name)
        (self.root / "Kconfig").write_text(TREE)
        os.environ["srctree"] = self.dir.name

    def fragment(self, name, text):
        path = self.root / name
        path.write_text(text)
        return str(path)

    def resolve(self, *fragments):
        return kconfiggen.resolve(str(self.root / "Kconfig"), list(fragments))

    def test_later_fragment_overrides_earlier(self):
        a = self.fragment("a", "CONFIG_COUNT=1\n")
        b = self.fragment("b", "CONFIG_COUNT=2\n")
        self.assertEqual(self.resolve(a, b).syms["COUNT"].str_value, "2")

    def test_unknown_symbol_is_an_error(self):
        with self.assertRaisesRegex(kconfiggen.ConfigError, "a:1: unknown symbol CONFIG_NOPE"):
            self.resolve(self.fragment("a", "CONFIG_NOPE=y\n"))

    def test_assignment_blocked_by_dependency_is_an_error(self):
        with self.assertRaisesRegex(kconfiggen.ConfigError, "CONFIG_NEEDS_OFF=y did not take effect.*OFF_DEP"):
            self.resolve(self.fragment("a", "CONFIG_NEEDS_OFF=y\n"))

    def test_explicit_disable_is_honoured(self):
        kconf = self.resolve(self.fragment("a", "# CONFIG_BASE is not set\n"))
        self.assertEqual(kconf.syms["BASE"].str_value, "n")

    def test_rust_consts_are_typed(self):
        rust = kconfiggen.render_rust(self.resolve())
        self.assertIn("pub const BASE: bool = true;", rust)
        self.assertIn("pub const GATED: bool = false;", rust)
        self.assertIn("pub const COUNT: u32 = 4;", rust)
        self.assertIn("pub const ADDR: usize = 0x1000;", rust)
        self.assertIn('pub const NAME: &str = "he\\"llo";', rust)

    def test_cfg_args_declare_every_bool_but_enable_only_set_ones(self):
        args = kconfiggen.render_cfg_args(self.resolve()).splitlines()
        self.assertIn("-Dunexpected_cfgs", args)
        self.assertIn("--check-cfg=cfg(CONFIG_GATED)", args)
        self.assertIn("--cfg=CONFIG_BASE", args)
        self.assertNotIn("--cfg=CONFIG_GATED", args)

    def test_frame_pointers_are_kept_only_when_asked_for(self):
        self.assertNotIn("-Cforce-frame-pointers=yes", kconfiggen.render_cfg_args(self.resolve()).splitlines())
        tree = TREE + '\nconfig FRAME_POINTER\n\tbool "frame pointers"\n\tdefault y\n'
        (self.root / "Kconfig").write_text(tree)
        self.assertIn("-Cforce-frame-pointers=yes", kconfiggen.render_cfg_args(self.resolve()).splitlines())

    def test_extra_overrides_from_flag(self):
        extra = kconfiggen.extra_fragment("COUNT=9,CONFIG_ADDR=0x20", str(self.root / "e"))
        kconf = self.resolve(extra)
        self.assertEqual(kconf.syms["COUNT"].str_value, "9")
        self.assertEqual(kconf.syms["ADDR"].str_value, "0x20")


ARCH_TREE = """\
config ARCH_IS_SET
	bool

config ONE
	bool "one"
	select ARCH_IS_SET
	select 64BIT

config TWO
	bool "two"
	select ARCH_IS_SET

config 64BIT
	bool
"""


class ArchTest(unittest.TestCase):
    """As Zephyr's ARCH_IS_SET: exactly one of the symbols that select it."""

    def setUp(self):
        self.dir = tempfile.TemporaryDirectory()
        self.addCleanup(self.dir.cleanup)
        self.root = pathlib.Path(self.dir.name)
        (self.root / "Kconfig").write_text(ARCH_TREE)
        os.environ["srctree"] = self.dir.name

    def resolve(self, text):
        path = self.root / "frag"
        path.write_text(text)
        return kconfiggen.resolve(str(self.root / "Kconfig"), [str(path)])

    def test_one_arch_resolves(self):
        self.assertEqual(self.resolve("CONFIG_ONE=y\n").syms["ONE"].str_value, "y")

    def test_no_arch_is_an_error(self):
        with self.assertRaisesRegex(kconfiggen.ConfigError, "exactly one of ONE, TWO must be set, not none"):
            self.resolve("")

    def test_two_arches_are_an_error(self):
        with self.assertRaisesRegex(kconfiggen.ConfigError, "not ONE, TWO"):
            self.resolve("CONFIG_ONE=y\nCONFIG_TWO=y\n")

    def test_a_name_starting_with_a_digit_is_prefixed_in_rust_only(self):
        kconf = self.resolve("CONFIG_ONE=y\n")
        self.assertIn("pub const _64BIT: bool = true;", kconfiggen.render_rust(kconf))
        self.assertIn("--cfg=CONFIG_64BIT", kconfiggen.render_cfg_args(kconf).splitlines())


if __name__ == "__main__":
    unittest.main()

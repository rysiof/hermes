import pathlib
import tempfile
import textwrap
import unittest

import dtcompile as dts
import dtgenerate as generate

BINDINGS = pathlib.Path("dts/bindings")

BASE = """\
/dts-v1/;
#define THE_IRQ 7
/ {
    #address-cells = <1>;
    #size-cells = <1>;
    chosen { hermes,sram = &ram0; };
    ram0: memory@1000 { compatible = "mmio-sram"; reg = <0x1000 0x100>; };
    pic: intc@2000 {
        compatible = "arm,armv7m-nvic";
        reg = <0x2000 0x10>;
        interrupt-controller;
        #interrupt-cells = <2>;
    };
    dev0: dev@3000 {
        compatible = "hermes,test-device";
        reg = <0x3000 0x10>;
        interrupt-parent = <&pic>;
        interrupts = <THE_IRQ 2>;
        value = <42>;
        name-string = "hi";
        flag;
        cells = <1 2 3>;
        peer = <&off>;
    };
    off: dev@4000 {
        compatible = "hermes,test-device";
        reg = <0x4000 0x10>;
        value = <1>;
        status = "disabled";
    };
};
"""


class Base(unittest.TestCase):
    def compile(self, text, overlays=()):
        with tempfile.TemporaryDirectory() as d:
            root = pathlib.Path(d)
            (root / "t.dts").write_text(textwrap.dedent(text))
            paths = []
            for i, overlay in enumerate(overlays):
                paths.append(root / f"o{i}.overlay")
                paths[-1].write_text(overlay)
            return dts.compile_tree(root / "t.dts", paths, [], [BINDINGS])


class CompileTest(Base):
    def test_macros_expand_and_hash_properties_survive(self):
        node = next(n for n in self.compile(BASE)["nodes"] if n["path"] == "/dev@3000")
        self.assertEqual(node["interrupts"][0]["cells"], {"irq": 7, "priority": 2})

    def test_overlay_changes_a_value(self):
        edt = self.compile(BASE, ["&dev0 { value = <99>; };"])
        node = next(n for n in edt["nodes"] if n["path"] == "/dev@3000")
        self.assertEqual(node["props"]["value"]["value"], 99)

    def test_missing_required_property_is_an_error(self):
        bad = BASE.replace("value = <42>;", "")
        with self.assertRaisesRegex(Exception, "value"):
            self.compile(bad)

    def test_dangling_phandle_is_an_error(self):
        with self.assertRaises(Exception):
            self.compile(BASE.replace("&off", "&nope"))

    def test_unit_address_order_gives_dependency_first_ordinals(self):
        nodes = {n["path"]: n for n in self.compile(BASE)["nodes"]}
        self.assertLess(nodes["/intc@2000"]["ordinal"], nodes["/dev@3000"]["ordinal"])


class GenerateTest(Base):
    def test_rust_has_typed_values(self):
        rust = generate.generate_rust(self.compile(BASE))
        self.assertIn("pub const REG_ADDR: usize = 0x3000;", rust)
        self.assertIn("pub const IRQ: u32 = 0x7;", rust)
        self.assertIn("pub const IRQ_PRIORITY: u8 = 0x2;", rust)
        self.assertIn("pub const VALUE: u32 = 0x2a;", rust)
        self.assertIn('pub const NAME_STRING: &str = "hi";', rust)
        self.assertIn("pub const FLAG: bool = true;", rust)
        self.assertIn("pub const CELLS: [u32; 3] = [0x1, 0x2, 0x3];", rust)
        self.assertIn("pub use super::dev_4000 as PEER;", rust)
        self.assertIn("pub use super::nodes::dev_3000 as dev0;", rust)

    def test_foreach_skips_disabled_nodes(self):
        rust = generate.generate_rust(self.compile(BASE))
        self.assertIn("$m!(dev_3000);", rust)
        self.assertNotIn("$m!(dev_4000);", rust)

    def test_foreach_exists_for_compats_with_no_nodes(self):
        rust = generate.generate_rust(self.compile(BASE))
        self.assertIn("macro_rules! dt_foreach_okay_arm_pl011", rust)

    def test_kconfig_reflects_enabled_compats(self):
        kconfig = generate.generate_kconfig(self.compile(BASE))
        self.assertIn("config DT_HAS_HERMES_TEST_DEVICE_ENABLED\n\tdef_bool y", kconfig)
        self.assertIn("config DT_HAS_ARM_PL011_ENABLED\n\tdef_bool n", kconfig)

    def test_memory_without_flash_aliases_rom(self):
        ld = generate.generate_memory_ld(self.compile(BASE))
        self.assertIn("RAM (rwx) : ORIGIN = 0x1000, LENGTH = 0x100", ld)
        self.assertIn('REGION_ALIAS("ROM", RAM);', ld)

    def test_memory_requires_sram(self):
        with self.assertRaisesRegex(ValueError, "hermes,sram"):
            generate.generate_memory_ld(self.compile(BASE.replace("hermes,sram = &ram0;", "")))


if __name__ == "__main__":
    unittest.main()

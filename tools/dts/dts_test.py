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

    def test_foreach_unchosen_leaves_out_the_kernels_clock_only(self):
        tree = BASE.replace("hermes,sram = &ram0;", "hermes,sram = &ram0; hermes,timer = &dev0;")
        rust = generate.generate_rust(self.compile(tree, ["&off { status = \"okay\"; };"]))
        self.assertIn("macro_rules! dt_foreach_okay_hermes_test_device {\n    ($m:ident) => { $m!(dev_3000); $m!(dev_4000); };", rust)
        self.assertIn("macro_rules! dt_foreach_okay_unchosen_hermes_test_device {\n    ($m:ident) => { $m!(dev_4000); };", rust)
        # Another chosen property, such as a console's, leaves it in.
        tree = BASE.replace("hermes,sram = &ram0;", "hermes,sram = &ram0; hermes,console = &dev0;")
        rust = generate.generate_rust(self.compile(tree))
        self.assertIn("macro_rules! dt_foreach_okay_unchosen_hermes_test_device {\n    ($m:ident) => { $m!(dev_3000); };", rust)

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


POWER = BASE.replace(
    "    off: dev@4000 {",
    """\
    outer: outer {
        compatible = "hermes,sim-power-domain";
        #power-domain-cells = <0>;
    };
    inner: inner {
        compatible = "hermes,sim-power-domain";
        #power-domain-cells = <0>;
        power-domains = <&outer>;
    };
    leaf: leaf {
        compatible = "hermes,test-device";
        value = <3>;
        power-domains = <&inner>;
    };
    power-states {
        idle {
            compatible = "hermes,power-state";
            power-state-name = "runtime-idle";
            min-residency-us = <10>;
            exit-latency-us = <1>;
        };
        ram {
            compatible = "hermes,power-state";
            power-state-name = "suspend-to-ram";
            min-residency-us = <5000>;
            exit-latency-us = <500>;
        };
    };
    off: dev@4000 {""",
)
_OUTER = 'outer: outer {\n        compatible = "hermes,sim-power-domain";'


class PowerTest(Base):
    def nodes(self, text=POWER):
        return {n["path"]: n for n in self.compile(text)["nodes"]}

    def test_a_domain_starts_before_what_it_powers(self):
        nodes = self.nodes()
        self.assertLess(nodes["/outer"]["ordinal"], nodes["/inner"]["ordinal"])
        self.assertLess(nodes["/inner"]["ordinal"], nodes["/leaf"]["ordinal"])

    def test_every_node_says_who_powers_it(self):
        nodes = self.nodes()
        rust = generate.generate_rust(self.compile(POWER))
        self.assertIn(f"pub const POWER_DOMAIN: Option<u32> = Some({nodes['/inner']['ordinal']});", rust)
        self.assertIn(f"pub const POWER_DOMAIN: Option<u32> = Some({nodes['/outer']['ordinal']});", rust)
        self.assertIn("pub const POWER_DOMAIN: Option<u32> = None;", rust)

    def test_each_node_says_what_it_requires_and_supports(self):
        nodes = self.nodes()
        rust = generate.generate_rust(self.compile(POWER))
        outer, inner, leaf = (nodes[p]["ordinal"] for p in ("/outer", "/inner", "/leaf"))
        # The leaf's module: it requires its domain, and nothing requires it.
        module = rust[rust.index('pub const PATH: &str = "/leaf";') :]
        module = module[: module.index("    }")]
        self.assertIn(f"pub const REQUIRES: &[u32] = &[{inner}];", module)
        self.assertIn("pub const SUPPORTS: &[u32] = &[];", module)
        module = rust[rust.index('pub const PATH: &str = "/inner";') :]
        module = module[: module.index("    }")]
        self.assertIn(f"pub const REQUIRES: &[u32] = &[{outer}];", module)
        self.assertIn(f"pub const SUPPORTS: &[u32] = &[{leaf}];", module)

    def test_the_tree_is_generated_as_a_table(self):
        nodes = self.nodes()
        rust = generate.generate_rust(self.compile(POWER))
        edges = [
            f"({nodes['/inner']['ordinal']}, {nodes['/outer']['ordinal']})",
            f"({nodes['/leaf']['ordinal']}, {nodes['/inner']['ordinal']})",
        ]
        self.assertIn(f"pub const DOMAIN_EDGES: [(u32, u32); 2] = [{', '.join(edges)}];", rust)

    def test_a_disabled_child_isnt_in_the_tree(self):
        text = POWER.replace("value = <3>;", 'value = <3>; status = "disabled";')
        self.assertIn("DOMAIN_EDGES: [(u32, u32); 1]", generate.generate_rust(self.compile(text)))

    def test_an_enabled_child_of_a_disabled_domain_is_an_error(self):
        text = POWER.replace(_OUTER, _OUTER + '\n        status = "disabled";')
        with self.assertRaisesRegex(ValueError, "is disabled"):
            generate.generate_rust(self.compile(text))

    def test_a_cycle_of_domains_is_an_error(self):
        text = POWER.replace(_OUTER, _OUTER + "\n        power-domains = <&inner>;")
        with self.assertRaisesRegex(ValueError, "cycle"):
            generate.generate_rust(self.compile(text))

    def test_two_domains_for_one_device_is_an_error(self):
        text = POWER.replace("power-domains = <&inner>;", "power-domains = <&inner &outer>;")
        with self.assertRaisesRegex(ValueError, "only one entry"):
            generate.generate_rust(self.compile(text))

    def test_labels_and_path_are_there_to_look_up(self):
        rust = generate.generate_rust(self.compile(POWER))
        self.assertIn('pub const PATH: &str = "/leaf";', rust)
        self.assertIn('pub const LABELS: &[&str] = &["leaf"];', rust)

    def test_power_states_are_generated_as_a_table(self):
        rust = generate.generate_rust(self.compile(POWER))
        self.assertIn(
            'pub const STATES: [(&str, u32, u32); 2] = [("runtime-idle", 10, 1), ("suspend-to-ram", 5000, 500)];',
            rust,
        )

    def test_no_power_states_gives_an_empty_table(self):
        rust = generate.generate_rust(self.compile(BASE))
        self.assertIn("pub const STATES: [(&str, u32, u32); 0] = [];", rust)
        self.assertIn("pub const DOMAIN_EDGES: [(u32, u32); 0] = [];", rust)

    PSTATES = BASE.replace(
        "    off: dev@4000 {",
        """\
    performance-states {
        fast { compatible = "hermes,pstate"; load-threshold = <80>; frequency-hz = <1000000000>; };
        slow { compatible = "hermes,pstate"; load-threshold = <0>; frequency-hz = <100000000>; };
    };
    off: dev@4000 {""",
    )

    def test_pstates_are_a_table_in_the_devicetrees_order(self):
        rust = generate.generate_rust(self.compile(self.PSTATES))
        self.assertIn("pub const PSTATES: [(u8, u32); 2] = [(80, 1000000000), (0, 100000000)];", rust)
        rust = generate.generate_rust(self.compile(BASE))
        self.assertIn("pub const PSTATES: [(u8, u32); 0] = [];", rust)

    def test_pstates_out_of_order_are_an_error(self):
        text = self.PSTATES.replace("<80>", "<0>", 1).replace("load-threshold = <0>; frequency-hz = <100000000>", "load-threshold = <80>; frequency-hz = <100000000>")
        with self.assertRaisesRegex(ValueError, "decreasing load-threshold"):
            generate.generate_rust(self.compile(text))
        # Two the same is no order either: the second could never be chosen.
        with self.assertRaisesRegex(ValueError, "decreasing load-threshold"):
            generate.generate_rust(self.compile(self.PSTATES.replace("<80>", "<0>", 1)))
        with self.assertRaisesRegex(ValueError, "percentage"):
            generate.generate_rust(self.compile(self.PSTATES.replace("<80>", "<180>")))

    def test_a_state_described_twice_is_an_error(self):
        text = POWER.replace('"suspend-to-ram"', '"runtime-idle"')
        with self.assertRaisesRegex(ValueError, "described twice"):
            generate.generate_rust(self.compile(text))

    def test_an_unknown_state_name_is_an_error(self):
        with self.assertRaises(Exception):
            self.compile(POWER.replace('"suspend-to-ram"', '"nap"'))

    def test_a_node_on_a_bus_can_find_its_controller(self):
        text = BASE.replace(
            "    off: dev@4000 {",
            """    i2c0: i2c@5000 {
        compatible = "hermes,sim-i2c";
        #address-cells = <1>;
        #size-cells = <0>;
        chip: eeprom@50 {
            compatible = "atmel,at24";
            reg = <0x50>;
            size = <256>;
            pagesize = <8>;
            address-width = <8>;
            timeout = <5>;
        };
    };
    off: dev@4000 {""",
        )
        rust = generate.generate_rust(self.compile(text))
        chip = rust[rust.index("pub mod i2c_5000_eeprom_50 {"):]
        self.assertIn("pub use super::i2c_5000 as PARENT;", chip[:chip.index("}")])
        self.assertIn("pub const REG_ADDR: usize = 0x50;", chip[:chip.index("}")])

    def test_kconfig_has_the_domain_driver_symbol(self):
        self.assertIn(
            "config DT_HAS_HERMES_SIM_POWER_DOMAIN_ENABLED\n\tdef_bool y",
            generate.generate_kconfig(self.compile(POWER)),
        )


def flash(parts, size="0x4000", erase="0x1000"):
    return f"""\
/dts-v1/;
/ {{
    #address-cells = <1>;
    #size-cells = <1>;
    chosen {{ hermes,sram = &ram0; }};
    ram0: memory@1000 {{ compatible = "mmio-sram"; reg = <0x1000 0x100>; }};
    sim_flash: sim-flash {{
        compatible = "hermes,sim-flash";
        reg = <0x0 {size}>;
        erase-block-size = <{erase}>;
        write-block-size = <4>;
        partitions {{
            compatible = "fixed-partitions";
            #address-cells = <1>;
            #size-cells = <1>;
            {parts}
        }};
    }};
}};
"""


class FlashMapTest(Base):
    GOOD = """
        boot_part: partition@0 { label = "boot"; reg = <0x0 0x1000>; read-only; };
        data_part: partition@1000 { reg = <0x1000 0x3000>; };
    """

    def generated(self, parts=GOOD, **kwargs):
        return generate.generate_rust(self.compile(flash(parts, **kwargs)))

    def test_partitions_are_generated_as_a_table(self):
        rust = self.generated()
        self.assertIn('("boot_part", "boot", "hermes,sim-flash", 0x0, 0x1000, true)', rust)
        self.assertIn('("data_part", "data_part", "hermes,sim-flash", 0x1000, 0x3000, false)', rust)

    def test_no_partitions_gives_an_empty_table(self):
        rust = generate.generate_rust(self.compile(BASE))
        self.assertIn("PARTITIONS: [(&str, &str, &str, usize, usize, bool); 0] = []", rust)

    def test_a_disabled_partition_isnt_there(self):
        rust = self.generated('off_part: partition@0 { reg = <0x0 0x1000>; status = "disabled"; };')
        self.assertNotIn("off_part", rust.split("pub mod flash_map")[1])

    def refuses(self, parts, message):
        with self.assertRaisesRegex(ValueError, message):
            self.generated(parts)

    def test_overlapping_partitions_are_an_error(self):
        self.refuses("a: partition@0 { reg = <0x0 0x2000>; }; b: partition@1000 { reg = <0x1000 0x1000>; };", "overlaps")

    def test_past_the_end_of_the_flash_is_an_error(self):
        self.refuses("a: partition@3000 { reg = <0x3000 0x2000>; };", "past the end")

    def test_part_of_an_erase_block_is_an_error(self):
        self.refuses("a: partition@800 { reg = <0x800 0x1000>; };", "erase blocks")
        self.refuses("a: partition@0 { reg = <0x0 0x800>; };", "erase blocks")

    def test_a_name_used_twice_is_an_error(self):
        self.refuses(
            'a: partition@0 { label = "x"; reg = <0x0 0x1000>; }; b: partition@1000 { label = "x"; reg = <0x1000 0x1000>; };',
            "used twice",
        )

    def test_a_partition_with_no_node_label_is_an_error(self):
        self.refuses("partition@0 { reg = <0x0 0x1000>; };", "node label")

    def test_kconfig_has_the_flash_simulator_symbol(self):
        kconfig = generate.generate_kconfig(self.compile(flash(self.GOOD)))
        self.assertIn("config DT_HAS_HERMES_SIM_FLASH_ENABLED\n\tdef_bool y", kconfig)


if __name__ == "__main__":
    unittest.main()

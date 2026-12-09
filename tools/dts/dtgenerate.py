"""Generates the Rust crate, Kconfig symbols and memory map from edt.json."""

import re


def _ident(text):
    return re.sub(r"[^A-Za-z0-9_]", "_", text)


def compat_ident(compat):
    """`arm,pl011` -> `arm_pl011`."""
    return _ident(compat).lower()


def compat_symbol(compat):
    """`arm,pl011` -> `DT_HAS_ARM_PL011_ENABLED`."""
    return f"DT_HAS_{_ident(compat).upper()}_ENABLED"


def node_ident(path):
    """`/soc/serial@9000000` -> `soc_serial_9000000`."""
    return _ident(path.strip("/")).lower() or "root"


def _prop_ident(name):
    return _ident(name.lstrip("#")).upper()


def _rust_prop(name, prop):
    """Returns the Rust item for one typed property, or None if it has no Rust form."""
    ident = _prop_ident(name)
    value, kind = prop["value"], prop["type"]
    if kind == "boolean":
        return f"pub const {ident}: bool = {'true' if value else 'false'};"
    if kind == "int":
        return f"pub const {ident}: u32 = {value:#x};"
    if kind == "string":
        return f'pub const {ident}: &str = "{value}";'
    if kind in ("array", "uint8-array"):
        items = ", ".join(f"{v:#x}" for v in value)
        return f"pub const {ident}: [u32; {len(value)}] = [{items}];"
    if kind == "string-array":
        items = ", ".join(f'"{v}"' for v in value)
        return f"pub const {ident}: [&str; {len(value)}] = [{items}];"
    if kind in ("phandle", "path"):
        return f"pub use super::{node_ident(value['phandle'])} as {ident};"
    return None


POWER_STATE_COMPAT = "hermes,power-state"


def _power_domain_of(node):
    """The path of the node supplying this one's power, from `power-domains`, or None."""
    prop = node["props"].get("power-domains")
    if prop is None:
        return None
    if len(prop["value"]) != 1:
        raise ValueError(f"{node['path']}: only one entry in power-domains is supported")
    return prop["value"][0]["phandle"]


def _validate_power_domains(nodes):
    """An enabled device can't get its power from a disabled one, which would never start."""
    by_path = {n["path"]: n for n in nodes}
    for node in nodes:
        domain = _power_domain_of(node)
        if domain is not None and node["okay"] and not by_path[domain]["okay"]:
            raise ValueError(f"{node['path']}: power domain {domain} is disabled")
        # edtlib allows dependency cycles, but walking this tree at run time relies on there being none.
        seen = {node["path"]}
        while domain is not None:
            if domain in seen:
                raise ValueError(f"{node['path']}: a cycle of power domains through {domain}")
            seen.add(domain)
            domain = _power_domain_of(by_path[domain])


def _node_module(node, by_path):
    domain = _power_domain_of(node)
    labels = ", ".join(f'"{label}"' for label in node["labels"])
    lines = [f"    /// `{node['path']}`", f"    pub mod {node_ident(node['path'])} {{"]
    lines.append(f"        pub const OKAY: bool = {'true' if node['okay'] else 'false'};")
    lines.append(f"        pub const ORDINAL: u32 = {node['ordinal']};")
    lines.append(f'        pub const PATH: &str = "{node["path"]}";')
    lines.append(f"        pub const LABELS: &[&str] = &[{labels}];")
    # The ordinal rather than the module, so that every node has the same item to name.
    parent = "None" if domain is None else f"Some({by_path[domain]['ordinal']})"
    lines.append(f"        pub const POWER_DOMAIN: Option<u32> = {parent};")
    # What this node depends on and what depends on it, by ordinal, as edtlib works them out from phandles,
    # parents and interrupt parents: Zephyr's device dependencies (`DEVICE_DEPS`). The root is everyone's.
    requires = sorted(by_path[p]["ordinal"] for p in node.get("depends_on", []) if p != "/")
    supports = sorted(
        n["ordinal"] for n in by_path.values() if node["path"] != "/" and node["path"] in n.get("depends_on", [])
    )
    lines.append(f"        pub const REQUIRES: &[u32] = &[{', '.join(map(str, requires))}];")
    lines.append(f"        pub const SUPPORTS: &[u32] = &[{', '.join(map(str, supports))}];")
    # What's on a bus finds the controller it's on through this.
    if node.get("parent"):
        lines.append(f"        pub use super::{node_ident(node['parent'])} as PARENT;")
    for i, reg in enumerate(node["regs"]):
        suffix = "" if i == 0 else f"_{i}"
        lines.append(f"        pub const REG_ADDR{suffix}: usize = {reg['addr']:#x};")
        if reg["size"] is not None:
            lines.append(f"        pub const REG_SIZE{suffix}: usize = {reg['size']:#x};")
    for i, irq in enumerate(node["interrupts"]):
        suffix = "" if i == 0 else f"_{i}"
        lines.append(f"        pub const IRQ{suffix}: u32 = {irq['cells']['irq']:#x};")
        if "priority" in irq["cells"]:
            lines.append(f"        pub const IRQ_PRIORITY{suffix}: u8 = {irq['cells']['priority']:#x};")
    for name, prop in sorted(node["props"].items()):
        item = _rust_prop(name, prop)
        if item:
            lines.append(f"        {item}")
    lines.append("    }")
    return lines


def _power_module(nodes):
    """Tables of what the power management code needs to see all at once."""
    states = [n for n in nodes if n["okay"] and n["matching_compat"] == POWER_STATE_COMPAT]
    names = [n["props"]["power-state-name"]["value"] for n in states]
    if len(set(names)) != len(names):
        raise ValueError(f"a power state is described twice: {sorted(names)}")
    rows = [
        f'("{n["props"]["power-state-name"]["value"]}", '
        f'{n["props"]["min-residency-us"]["value"]}, {n["props"]["exit-latency-us"]["value"]})'
        for n in states
    ]
    by_path = {n["path"]: n for n in nodes}
    edges = [
        f"({n['ordinal']}, {by_path[_power_domain_of(n)]['ordinal']})"
        for n in nodes
        if n["okay"] and _power_domain_of(n) is not None
    ]
    return [
        "/// The system's power states and how its devices get their power.",
        "pub mod power {",
        "    /// Each of `power-states`: its name, then its minimum residency and exit latency in",
        "    /// microseconds.",
        f"    pub const STATES: [(&str, u32, u32); {len(rows)}] = [{', '.join(rows)}];",
        "    /// Ordinals of an enabled device and the power domain above it, from `power-domains`.",
        f"    pub const DOMAIN_EDGES: [(u32, u32); {len(edges)}] = [{', '.join(edges)}];",
        "}",
        "",
    ]


PSTATE_COMPAT = "hermes,pstate"


def _cpu_freq_module(nodes):
    """The P-states, in the devicetree's order, which is the policies': each threshold below the last."""
    states = [n for n in nodes if n["okay"] and n["matching_compat"] == PSTATE_COMPAT]
    thresholds = [n["props"]["load-threshold"]["value"] for n in states]
    for before, after in zip(thresholds, thresholds[1:]):
        if after >= before:
            raise ValueError(f"P-states must be in order of decreasing load-threshold: {thresholds}")
    if any(t > 100 for t in thresholds):
        raise ValueError(f"a P-state's load-threshold is a percentage: {thresholds}")
    rows = [f'({n["props"]["load-threshold"]["value"]}, {n["props"]["frequency-hz"]["value"]})' for n in states]
    return [
        "/// CPU frequency scaling's P-states: each one's load threshold in percent, then its frequency.",
        "pub mod cpu_freq {",
        f"    pub const PSTATES: [(u8, u32); {len(rows)}] = [{', '.join(rows)}];",
        "}",
        "",
    ]


PARTITIONS_COMPAT = "fixed-partitions"


def _partitions(nodes):
    """Every enabled partition, as (device node, partition node), having checked that they make sense:
    a mistake here would have two things sharing flash, or an erase taking out more than it should."""
    by_path = {n["path"]: n for n in nodes}
    found = []
    for table in nodes:
        if table["matching_compat"] != PARTITIONS_COMPAT or not table["okay"]:
            continue
        device = by_path[table["path"].rsplit("/", 1)[0] or "/"]
        if not device["regs"] or device["regs"][0]["size"] is None:
            raise ValueError(f"{table['path']}: the flash it's in has no size")
        parts = [n for n in nodes if n["path"].rsplit("/", 1)[0] == table["path"] and n["okay"]]
        erase = device["props"].get("erase-block-size", {}).get("value", 1)
        spans = []
        for part in parts:
            if len(part["regs"]) != 1 or part["regs"][0]["size"] is None:
                raise ValueError(f"{part['path']}: a partition needs one offset and one size")
            start, size = part["regs"][0]["addr"], part["regs"][0]["size"]
            if start % erase or size % erase or size == 0:
                raise ValueError(f"{part['path']}: not whole erase blocks of {erase:#x}")
            if start + size > device["regs"][0]["size"]:
                raise ValueError(f"{part['path']}: goes past the end of the flash")
            spans.append((start, start + size, part["path"]))
        for (_, end, path), (start, _, other) in zip(sorted(spans), sorted(spans)[1:]):
            if start < end:
                raise ValueError(f"{other}: overlaps {path}")
        found += [(device, part) for part in parts]
    names = [part["props"]["label"]["value"] for _, part in found if "label" in part["props"]]
    if len(set(names)) != len(names):
        raise ValueError(f"a partition's name is used twice: {sorted(names)}")
    return found


def _flash_map_module(nodes):
    rows = []
    for device, part in _partitions(nodes):
        if not part["labels"]:
            raise ValueError(f"{part['path']}: a partition needs a node label to be found by")
        label = part["props"].get("label", {}).get("value", part["labels"][0])
        read_only = "true" if part["props"].get("read-only", {}).get("value") else "false"
        rows.append(
            f'("{part["labels"][0]}", "{label}", "{device["matching_compat"]}", '
            f'{part["regs"][0]["addr"]:#x}, {part["regs"][0]["size"]:#x}, {read_only})'
        )
    return [
        "/// Partitions of flash, from `fixed-partitions`.",
        "pub mod flash_map {",
        "    /// Each one's node label, name, flash's compatible, offset, size and whether it's read-only.",
        f"    pub const PARTITIONS: [(&str, &str, &str, usize, usize, bool); {len(rows)}] = [{', '.join(rows)}];",
        "}",
        "",
    ]


def generate_rust(edt):
    _validate_power_domains(edt["nodes"])
    by_path = {n["path"]: n for n in edt["nodes"]}
    lines = [
        "//! Generated from the devicetree. Do not edit.",
        "#![no_std]",
        "#![allow(non_snake_case)]",
        "",
        "pub mod nodes {",
    ]
    for node in edt["nodes"]:
        lines.extend(_node_module(node, by_path))
    lines += ["}", "", "pub mod labels {"]
    for node in edt["nodes"]:
        for label in node["labels"]:
            lines.append(f"    pub use super::nodes::{node_ident(node['path'])} as {_ident(label)};")
    lines += ["}", "", "pub mod chosen {"]
    for name, path in sorted(edt["chosen"].items()):
        lines.append(f"    pub use super::nodes::{node_ident(path)} as {_chosen_ident(name)};")
    lines += ["}", ""]
    lines += _power_module(edt["nodes"])
    lines += _cpu_freq_module(edt["nodes"])
    lines += _flash_map_module(edt["nodes"])

    for name, path in sorted(edt["chosen"].items()):
        compat = by_path[path]["matching_compat"]
        if compat:
            lines += [
                "/// Invokes `$m!(compat, node)` for this chosen node.",
                "#[macro_export]",
                f"macro_rules! dt_chosen_{_chosen_ident(name)} {{",
                f"    ($m:ident) => {{ $m!({compat_ident(compat)}, {node_ident(path)}); }};",
                "}",
                "",
            ]

    # And the same without the kernel's clock, `chosen { hermes,timer }`, for a driver of a kind of device of
    # which the kernel may have taken one for its clock, such as a counter on a timer. Only that chosen property:
    # a console UART, say, is still its driver's.
    chosen = {edt["chosen"]["hermes,timer"]} if "hermes,timer" in edt["chosen"] else set()
    for compat in edt["binding_compats"]:
        okay = [n for n in edt["nodes"] if n["okay"] and n["matching_compat"] == compat]
        calls = " ".join(f"$m!({node_ident(n['path'])});" for n in okay)
        unchosen = " ".join(f"$m!({node_ident(n['path'])});" for n in okay if n["path"] not in chosen)
        lines += [
            "#[macro_export]",
            f"macro_rules! dt_foreach_okay_{compat_ident(compat)} {{",
            f"    ($m:ident) => {{ {calls} }};",
            "}",
            "",
            "#[macro_export]",
            f"macro_rules! dt_foreach_okay_unchosen_{compat_ident(compat)} {{",
            f"    ($m:ident) => {{ {unchosen} }};",
            "}",
            "",
        ]
    return "\n".join(lines)


def _chosen_ident(name):
    return _ident(name.removeprefix("hermes,")).lower()


def generate_kconfig(edt):
    okay = {n["matching_compat"] for n in edt["nodes"] if n["okay"]}
    lines = ["# Generated from the devicetree. Do not edit.", ""]
    for compat in edt["binding_compats"]:
        value = "y" if compat in okay else "n"
        lines += [f"config {compat_symbol(compat)}", f"\tdef_bool {value}", ""]
    return "\n".join(lines)


def generate_memory_ld(edt):
    by_path = {n["path"]: n for n in edt["nodes"]}
    if "hermes,sram" not in edt["chosen"]:
        raise ValueError("chosen node must set hermes,sram")

    def region(name, chosen, attrs):
        reg = by_path[edt["chosen"][chosen]]["regs"][0]
        return f"    {name} ({attrs}) : ORIGIN = {reg['addr']:#x}, LENGTH = {reg['size']:#x}"

    lines = ["/* Generated from the devicetree. Do not edit. */", "MEMORY", "{"]
    if "hermes,flash" in edt["chosen"]:
        lines += [region("ROM", "hermes,flash", "rx"), region("RAM", "hermes,sram", "rwx"), "}"]
    else:
        lines += [region("RAM", "hermes,sram", "rwx"), "}", 'REGION_ALIAS("ROM", RAM);']
    return "\n".join(lines) + "\n"

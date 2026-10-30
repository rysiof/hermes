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


def _node_module(node):
    lines = [f"    /// `{node['path']}`", f"    pub mod {node_ident(node['path'])} {{"]
    lines.append(f"        pub const OKAY: bool = {'true' if node['okay'] else 'false'};")
    lines.append(f"        pub const ORDINAL: u32 = {node['ordinal']};")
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


def generate_rust(edt):
    lines = [
        "//! Generated from the devicetree. Do not edit.",
        "#![no_std]",
        "#![allow(non_snake_case)]",
        "",
        "pub mod nodes {",
    ]
    for node in edt["nodes"]:
        lines.extend(_node_module(node))
    lines += ["}", "", "pub mod labels {"]
    for node in edt["nodes"]:
        for label in node["labels"]:
            lines.append(f"    pub use super::nodes::{node_ident(node['path'])} as {_ident(label)};")
    lines += ["}", "", "pub mod chosen {"]
    for name, path in sorted(edt["chosen"].items()):
        lines.append(f"    pub use super::nodes::{node_ident(path)} as {_chosen_ident(name)};")
    lines += ["}", ""]

    by_path = {n["path"]: n for n in edt["nodes"]}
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

    for compat in edt["binding_compats"]:
        okay = [n for n in edt["nodes"] if n["okay"] and n["matching_compat"] == compat]
        calls = " ".join(f"$m!({node_ident(n['path'])});" for n in okay)
        lines += [
            "#[macro_export]",
            f"macro_rules! dt_foreach_okay_{compat_ident(compat)} {{",
            f"    ($m:ident) => {{ {calls} }};",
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

"""Turns devicetree source into edt.json, the only input later stages read."""

import io
import pathlib
import tempfile

import pcpp
import yaml
from devicetree import edtlib


class _Preprocessor(pcpp.Preprocessor):
    """A C preprocessor that leaves devicetree `#address-cells`-style lines alone."""

    def __init__(self):
        super().__init__()
        self.line_directive = None

    def on_directive_unknown(self, directive, toks, ifpassthru, precedingtoks):
        raise pcpp.OutputDirective(pcpp.Action.IgnoreAndPassThrough)

    def on_comment(self, tok):
        return False

    def on_error(self, file, line, msg):
        raise ValueError(f"{file}:{line}: {msg}")


def preprocess(dts_path, overlays, include_dirs):
    """Returns the preprocessed text of a source file and its overlays, in order."""
    preprocessor = _Preprocessor()
    for directory in [pathlib.Path(dts_path).parent, *include_dirs]:
        preprocessor.add_path(str(directory))
    source = "".join(f'#include "{pathlib.Path(p).resolve()}"\n' for p in [dts_path, *overlays])
    preprocessor.parse(source, "<hermes>")
    out = io.StringIO()
    preprocessor.write(out)
    return out.getvalue()


def _value(value):
    """Reduces an edtlib property value to JSON, with phandles as node paths."""
    if isinstance(value, edtlib.Node):
        return {"phandle": value.path}
    if isinstance(value, edtlib.ControllerAndData):
        return {"phandle": value.controller.path, "cells": dict(value.data)}
    if isinstance(value, list):
        return [_value(v) for v in value]
    if isinstance(value, (bool, int, str)) or value is None:
        return value
    if isinstance(value, bytes):
        return list(value)
    return None


def _node(node):
    interrupts = [
        {"controller": i.controller.path, "cells": dict(i.data)}
        for i in node.interrupts
    ]
    props = {}
    for name, prop in node.props.items():
        if name in ("compatible", "status", "reg", "interrupts", "interrupt-parent"):
            continue
        value = _value(prop.val)
        if value is not None:
            props[name] = {"type": prop.type, "value": value}
    return {
        "path": node.path,
        "parent": node.parent.path if node.parent else None,
        "compatible": list(node.compats),
        "matching_compat": node.matching_compat,
        "okay": node.status == "okay",
        "ordinal": node.dep_ordinal,
        "labels": list(node.labels),
        "regs": [{"addr": r.addr, "size": r.size} for r in node.regs],
        "interrupts": interrupts,
        "props": props,
        "depends_on": [d.path for d in node.depends_on],
    }


def compile_tree(dts_path, overlays, include_dirs, binding_dirs):
    """Returns the JSON-ready description of a board's final devicetree."""
    text = preprocess(dts_path, overlays, include_dirs)
    with tempfile.NamedTemporaryFile("w", suffix=".dts", delete_on_close=False) as f:
        f.write(text)
        f.close()
        edt = edtlib.EDT(f.name, [str(d) for d in binding_dirs], warn_reg_unit_address_mismatch=False)
    compats = sorted(_binding_compats(binding_dirs))
    return {
        "nodes": [_node(n) for n in edt.nodes],
        "chosen": {name: node.path for name, node in edt.chosen_nodes.items()},
        "binding_compats": compats,
        "final_dts": text,
    }


def _binding_compats(binding_dirs):
    """Every compatible with a binding, whether or not this tree uses it."""
    compats = set()
    for directory in binding_dirs:
        for path in pathlib.Path(directory).rglob("*.yaml"):
            binding = yaml.safe_load(path.read_text())
            if binding and "compatible" in binding:
                compats.add(binding["compatible"])
    return compats

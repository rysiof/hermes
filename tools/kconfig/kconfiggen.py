"""Resolves a Kconfig tree and renders it for rustc.

Strict by design: an unknown symbol or an assignment that does not survive
dependency resolution is an error, since silently ignored settings are the most
common way Kconfig misleads people.
"""

import re

import kconfiglib

_ASSIGNMENT = re.compile(r"^\s*CONFIG_([A-Za-z0-9_]+)=(.*)$")
_UNSET = re.compile(r"^\s*#\s*CONFIG_([A-Za-z0-9_]+) is not set")


class ConfigError(Exception):
    pass


def _requested(path):
    """Yields (symbol name, value, line number) for each assignment in a fragment."""
    with open(path) as f:
        for lineno, line in enumerate(f, 1):
            if m := _ASSIGNMENT.match(line):
                yield m[1], m[2].strip().strip('"'), lineno
            elif m := _UNSET.match(line):
                yield m[1], "n", lineno


def extra_fragment(extra, scratch):
    """Writes `A=y,B=2` style overrides to a fragment file and returns its path."""
    with open(scratch, "w") as f:
        for item in filter(None, (i.strip() for i in extra.split(","))):
            f.write(f"CONFIG_{item.removeprefix('CONFIG_')}\n")
    return scratch


def resolve(kconfig_root, fragments):
    """Loads the tree and applies fragments in order, later ones overriding earlier."""
    kconf = kconfiglib.Kconfig(kconfig_root, warn_to_stderr=False)
    kconf.warn_assign_override = False
    kconf.warn_assign_redun = False
    wanted = {}
    errors = []
    for fragment in fragments:
        for name, value, lineno in _requested(fragment):
            if name not in kconf.syms or not kconf.syms[name].nodes:
                errors.append(f"{fragment}:{lineno}: unknown symbol CONFIG_{name}")
            else:
                wanted[name] = (value, f"{fragment}:{lineno}")
        kconf.load_config(fragment, replace=False)
    for name, (value, where) in wanted.items():
        sym = kconf.syms[name]
        if sym.str_value != value:
            why = kconfiglib.expr_str(sym.direct_dep) if sym.direct_dep is not kconf.y else "its type or range"
            errors.append(
                f"{where}: CONFIG_{name}={value} did not take effect, "
                f"resolved to '{sym.str_value}' (depends on: {why})"
            )
    errors += _arch_errors(kconf)
    if errors:
        raise ConfigError("\n".join(errors))
    return kconf


def _arch_errors(kconf):
    """Exactly one arch, as Zephyr's ARCH_IS_SET is there to check: the symbols that select it."""
    if "ARCH_IS_SET" not in kconf.syms:
        return []
    arches = [s for s in kconf.unique_defined_syms if any(t.name == "ARCH_IS_SET" for t, _ in s.selects)]
    chosen = [s.name for s in arches if s.str_value == "y"]
    if len(chosen) == 1:
        return []
    names = ", ".join(sorted(s.name for s in arches))
    return [f"exactly one of {names} must be set, not {', '.join(chosen) or 'none'}"]


def symbols(kconf):
    """All user-visible symbols, in name order."""
    return sorted(
        (s for s in kconf.unique_defined_syms if s.nodes),
        key=lambda s: s.name,
    )


def _rust_name(name):
    """Zephyr's 64BIT isn't an identifier, so it's _64BIT in Rust; its cfg is still CONFIG_64BIT."""
    return f"_{name}" if name[0].isdigit() else name


def _rust_const(sym):
    name = _rust_name(sym.name)
    if sym.orig_type in (kconfiglib.BOOL, kconfiglib.TRISTATE):
        return f"pub const {name}: bool = {'true' if sym.str_value == 'y' else 'false'};"
    # A string can be empty and still be what was asked for, where its dependencies are met.
    if sym.orig_type == kconfiglib.STRING and not sym.str_value and kconfiglib.expr_value(sym.direct_dep):
        return f'pub const {name}: &str = "";'
    if not sym.str_value:
        return None
    if sym.orig_type == kconfiglib.INT:
        value = int(sym.str_value)
        kind = "u32" if 0 <= value <= 0xFFFF_FFFF else "i64"
        return f"pub const {name}: {kind} = {value};"
    if sym.orig_type == kconfiglib.HEX:
        return f"pub const {name}: usize = {int(sym.str_value, 16):#x};"
    if sym.orig_type == kconfiglib.STRING:
        escaped = sym.str_value.replace("\\", "\\\\").replace('"', '\\"')
        return f'pub const {name}: &str = "{escaped}";'
    return None


def render_rust(kconf):
    # Zephyr's names aren't all upper case: PTP_UDP_IPv4_PROTOCOL is one.
    lines = ["//! Generated from Kconfig. Do not edit.", "#![no_std]", "#![allow(non_upper_case_globals)]", ""]
    lines += filter(None, map(_rust_const, symbols(kconf)))
    return "\n".join(lines) + "\n"


def render_cfg_args(kconf):
    """A rustc argfile. Every symbol is declared so a misspelled cfg fails the build."""
    lines = ["-Dunexpected_cfgs"]
    for sym in symbols(kconf):
        if sym.orig_type in (kconfiglib.BOOL, kconfiglib.TRISTATE):
            lines.append(f"--check-cfg=cfg(CONFIG_{sym.name})")
            if sym.str_value == "y":
                lines.append(f"--cfg=CONFIG_{sym.name}")
    # A walk of the stack needs every frame to keep its record.
    frame_pointer = kconf.syms.get("FRAME_POINTER")
    if frame_pointer is not None and frame_pointer.str_value == "y":
        lines.append("-Cforce-frame-pointers=yes")
    return "\n".join(lines) + "\n"


def render_linker(kconf):
    """Linker symbols taken from Kconfig."""
    return (
        f"__stack_size = {kconf.syms['BOOT_STACK_SIZE'].str_value};\n"
        f"__irq_stack_size = {kconf.syms['ISR_STACK_SIZE'].str_value};\n"
        f"__retained_size = {kconf.syms['RETAINED_RAM_SIZE'].str_value};\n"
        f"__null_guard_end = {_null_guard_end(kconf)};\n"
    )


def _null_guard_end(kconf):
    """Where the image's code may start, above what NULL_POINTER_EXCEPTION_DETECTION_MPU keeps from everyone."""
    size = kconf.syms.get("CORTEX_M_NULL_POINTER_EXCEPTION_PAGE_SIZE")
    if size is None or not size.str_value:
        return "0"
    return size.str_value


def render_dotconfig(kconf):
    return kconf._config_contents(None)

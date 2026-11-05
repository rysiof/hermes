#!/usr/bin/env python3
"""Checks that images built with the safety profile hold none of the subsystems it turns off.

Every function and static of the kernel's crates has a symbol naming its module path, in Rust's v0
mangling (`_RNvNtCs..._6hermes6loader4load` is `hermes::loader::load`). An image's symbol table is read with
pyelftools, each symbol's paths from a kernel crate decoded, and:

- no profile image may have a symbol under a module in FORBIDDEN;
- every profile image must have one under each module in REQUIRED, which is the kernel core it's for;
- every control image, the same application on the default configuration, must have symbols under at least
  one module in FORBIDDEN, as otherwise the check can't see what it's looking for, and proves nothing.

Inlining can hide a module's code in another's symbols, so absence of symbols is necessary rather than
sufficient: it's the Kconfig `#[cfg]` on each module in kernel/src/lib.rs that keeps the code out, and this
checks that the profile's configuration reaches it.

    profile_symbols.py --profile ELF... --control ELF...
"""

import argparse
import re
import sys

from elftools.elf.elffile import ELFFile

CRATES = ("hermes", "hermes_kcore", "hermes_drivers", "alloc")

# The modules the safety profile turns off, by the Kconfig symbol that does it.
FORBIDDEN = {
    "hermes::loader": "LOADER",
    "hermes::mem": "HEAP",
    "hermes::storage": "STORAGE",
    "hermes::fs": "FILE_SYSTEM",
    "hermes::retention": "RETAINED_MEM",
    "hermes::pm": "PM",
    "hermes::workq": "WORKQUEUE",
    "hermes::log": "LOG",
    "hermes::shell": "SHELL",
    "hermes::telemetry": "TELEMETRY",
    "hermes::tracing": "TRACING",
    "hermes::net": "NETWORKING",
    "hermes::coredump": "DEBUG_COREDUMP",
    "hermes::mm": "MM",
    "hermes::gui": "GUI",
    "hermes::usb": "USB_HOST_STACK",
    "hermes::pcie": "PCIE",
    "hermes_kcore::heap": "HEAP",
    "hermes_kcore::elf": "LOADER",
    "hermes_drivers::virtio": "VIRTIO",
    "hermes_drivers::storage": "STORAGE",
    # Rust's `alloc` crate at all: the kernel never allocates, and with no heap nothing may.
    "alloc": "HEAP",
}

# What the profile is for, and any application on it uses: present in every profile image. (The task watchdog is
# in the profile, but the linker drops it from an application that never calls it.)
REQUIRED = ("hermes::thread", "hermes::sync", "hermes::irq", "hermes::time", "hermes_kcore::sched")

_IDENT = re.compile(r"(?:s[0-9A-Za-z]*_)?(\d+)(_?)")
_CRATE = re.compile(r"C(?:s[0-9A-Za-z]*_)?(\d+)")


def paths(symbol):
    """Each `crate::module` path, two levels deep, that a v0-mangled symbol names, for the kernel's crates."""
    if not symbol.startswith("_R"):
        return set()
    found = set()
    for crate in _CRATE.finditer(symbol):
        length = int(crate[1])
        name = symbol[crate.end() : crate.end() + length]
        if name not in CRATES:
            continue
        if name == "alloc":
            found.add(name)
            continue
        at = crate.end() + length
        idents = []
        while len(idents) < 1 and (m := _IDENT.match(symbol, at)):
            start = m.end()
            idents.append(symbol[start : start + int(m[1])])
            at = start + int(m[1])
        if idents and idents[0]:
            found.add(f"{name}::{idents[0]}")
    return found


def modules(path):
    with open(path, "rb") as f:
        elf = ELFFile(f)
        table = elf.get_section_by_name(".symtab")
        if table is None:
            raise SystemExit(f"{path}: no symbol table, so nothing can be checked")
        out = set()
        for symbol in table.iter_symbols():
            out |= paths(symbol.name)
        return out


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--profile", nargs="+", required=True)
    parser.add_argument("--control", nargs="+", required=True)
    args = parser.parse_args(argv)
    problems = []
    for path in args.profile:
        present = modules(path)
        for module in sorted(present & FORBIDDEN.keys()):
            problems.append(f"{path}: has {module}, which CONFIG_{FORBIDDEN[module]} is off for in the safety profile")
        for module in REQUIRED:
            if module not in present:
                problems.append(f"{path}: has nothing of {module}, so this check can't be reading it")
        print(f"{path}: {len(present)} kernel modules, none turned off by the profile" if not present & FORBIDDEN.keys() else "")
    for path in args.control:
        seen = modules(path) & FORBIDDEN.keys()
        if not seen:
            problems.append(f"{path}: the control has none of the modules the profile turns off, so the check proves nothing")
        print(f"{path}: control has {', '.join(sorted(seen))}")
    for problem in problems:
        print("profile:", problem, file=sys.stderr)
    return 1 if problems else 0


if __name__ == "__main__":
    sys.exit(main())

"""Backtraces an image prints (`EXCEPTION_STACK_TRACE`, docs/DESIGN.md §7.70), looked up in its symbols.

An image has no symbols of its own to print, so it prints addresses, one a line as `  #N 0x...` after a
`backtrace:` line, and this finds each in the ELF's symbol table: the function whose range holds it. A
return address is just after its call, so it's looked up one byte back, which is in the call itself.
"""

import re

from elftools.elf.elffile import ELFFile
from elftools.elf.sections import SymbolTableSection

_FRAME = re.compile(r"^\s*#(\d+) 0x([0-9a-fA-F]+)\s*$")


def frames(output):
    """The addresses of the last backtrace in `output`, in order."""
    found = None
    for line in output.splitlines():
        if line.strip() == "backtrace:":
            found = []
        elif found is not None:
            match = _FRAME.match(line)
            if match is None:
                if found:
                    break
                continue
            found.append(int(match.group(2), 16))
    return found or []


def functions(elf_file):
    """The ELF's functions, as (start, end, name), sorted."""
    elf = ELFFile(elf_file)
    out = []
    for section in elf.iter_sections():
        if not isinstance(section, SymbolTableSection):
            continue
        for symbol in section.iter_symbols():
            if symbol["st_info"]["type"] != "STT_FUNC" or not symbol.name:
                continue
            start = symbol["st_value"] & ~1  # A Thumb function's address has its low bit set.
            out.append((start, start + max(symbol["st_size"], 1), symbol.name))
    return sorted(out)


def lookup(table, address):
    """The function holding `address`, or None."""
    for start, end, name in table:
        if start <= address < end:
            return name
    return None


def symbolize(image_path, output):
    """Each frame of the image's last backtrace, as (address, function or None). The first is where a fault
    was, which is looked up as it is; the rest are return addresses."""
    addresses = frames(output)
    if not addresses:
        return []
    with open(image_path, "rb") as f:
        table = functions(f)
    return [(address, lookup(table, address if i == 0 else address - 1)) for i, address in enumerate(addresses)]


def demangled_contains(name, wanted):
    """Whether a symbol, mangled by Rust's legacy or v0 scheme or not at all, names `wanted`."""
    return name is not None and wanted in name


def check(image_path, output, expected):
    """Problems, if the backtrace doesn't name each of `expected` in order."""
    symbols = symbolize(image_path, output)
    if not symbols:
        return ["no backtrace was printed"]
    at = 0
    for wanted in expected:
        while at < len(symbols) and not demangled_contains(symbols[at][1], wanted):
            at += 1
        if at == len(symbols):
            named = [name for _, name in symbols]
            return [f"the backtrace doesn't name {wanted} where expected: {named}"]
        at += 1
    return []


def render(symbols):
    return "\n".join(f"  #{i} {address:#x} {name or '?'}" for i, (address, name) in enumerate(symbols))

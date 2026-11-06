"""Reads a core dump in Zephyr's format, as a Hermes image writes one, and says what's in it.

    coredump_decode.py console.log                  # what the dump on a console says
    coredump_decode.py console.log --bin dump.bin   # and the raw dump, for coredump_gdbserver.py

Written from the format's description in `hermes_kcore::coredump`, apart from Zephyr's own parser, so
that each can be held to the other. A dump on a console is the lines between `#CD:BEGIN#` and
`#CD:END#`; one that ends `#CD:ERROR CANNOT DUMP#` instead is refused.
"""

import argparse
import dataclasses
import struct
import sys

PREFIX = "#CD:"
BEGIN = PREFIX + "BEGIN#"
END = PREFIX + "END#"
ERROR = PREFIX + "ERROR CANNOT DUMP#"

TARGETS = {0: "unknown", 1: "x86", 2: "x86_64", 3: "arm_cortex_m", 4: "risc_v", 5: "xtensa", 6: "arm64"}
REASONS = {0: "K_ERR_CPU_EXCEPTION", 1: "K_ERR_SPURIOUS_IRQ", 2: "K_ERR_STACK_CHK_FAIL", 3: "K_ERR_KERNEL_OOPS", 4: "K_ERR_KERNEL_PANIC"}

_RISCV = ["zero", "ra", "sp", "gp", "tp", "t0", "t1", "t2", "s0", "s1"] + [f"a{i}" for i in range(8)] + [f"s{i}" for i in range(2, 12)] + [f"t{i}" for i in range(3, 7)] + ["pc"]

# The registers in each target's architecture block, in order, by (target, version): what Zephyr's
# `arch_coredump_info_dump` lays out for each.
LAYOUTS = {
    (3, 1): ("<9I", ["r0", "r1", "r2", "r3", "r12", "lr", "pc", "xpsr", "sp"]),
    (3, 2): ("<17I", ["r0", "r1", "r2", "r3", "r12", "lr", "pc", "xpsr", "sp"] + [f"r{i}" for i in range(4, 12)]),
    (4, 3): ("<33I", _RISCV),
    (4, 4): ("<33Q", _RISCV),
    (6, 1): ("<22Q", [f"x{i}" for i in range(19)] + ["lr", "spsr", "pc"]),
    (6, 2): ("<24Q", [f"x{i}" for i in range(19)] + ["lr", "spsr", "pc", "fp", "sp"]),
    (1, 1): ("<13I", ["vector", "code", "eax", "ecx", "edx", "ebx", "esp", "ebp", "esi", "edi", "eip", "eflags", "cs"]),
    # The SoC, the block's own version and the toolchain, then the registers as a dc233c has them, with
    # SCOMPARE1 and the loop registers.
    (5, 1): (
        "<BHB25I",
        ["soc", "block_version", "toolchain", "pc", "exccause", "excvaddr", "sar", "ps", "scompare1"]
        + [f"a{i}" for i in range(16)]
        + ["lbeg", "lend", "lcount"],
    ),
    (2, 1): (
        "<22Q",
        ["vector", "code", "rax", "rcx", "rdx", "rsi", "rdi", "rsp", "r8", "r9", "r10", "r11", "rip", "eflags", "cs", "ss", "rbp", "rbx", "r12", "r13", "r14", "r15"],
    ),
}


class DecodeError(Exception):
    pass


@dataclasses.dataclass
class Dump:
    version: int
    target: int
    pointer_bytes: int
    reason: int
    arch_version: int | None = None
    registers: dict = dataclasses.field(default_factory=dict)
    memory: list = dataclasses.field(default_factory=list)

    def read(self, address, length):
        """What the dump has of memory at `address`, or None if no block has all of it."""
        for start, data in self.memory:
            if start <= address and address + length <= start + len(data):
                return data[address - start : address - start + length]
        return None

    def pc(self):
        for name in ("pc", "rip", "eip"):
            if name in self.registers:
                return self.registers[name]
        return None


def from_console(text):
    """The raw dump in a console's output. Exactly one has to be there, and whole."""
    dumps = []
    current = None
    for line in text.splitlines():
        line = line.strip("\r")
        at = line.find(PREFIX)
        if at < 0:
            continue
        body = line[at:]
        if body == BEGIN:
            if current is not None:
                raise DecodeError("a dump began inside another")
            current = bytearray()
        elif body == END:
            if current is None:
                raise DecodeError("a dump ended that hadn't begun")
            dumps.append(bytes(current))
            current = None
        elif body == ERROR:
            raise DecodeError("the image said it couldn't make a dump")
        elif current is not None:
            digits = body[len(PREFIX) :]
            try:
                current += bytes.fromhex(digits)
            except ValueError as error:
                raise DecodeError(f"not hex: {digits!r}") from error
    if current is not None:
        raise DecodeError("a dump that never ended")
    if len(dumps) != 1:
        raise DecodeError(f"{len(dumps)} dumps on the console, not one")
    return dumps[0]


def parse(raw):
    try:
        return _parse(raw)
    except struct.error as error:
        raise DecodeError(f"a block cut short: {error}") from error


def _parse(raw):
    if len(raw) < 12 or raw[:2] != b"ZE":
        raise DecodeError("no ZE header")
    version, target, pointer_log, _flags, reason = struct.unpack_from("<HHBBI", raw, 2)
    if pointer_log not in (5, 6):
        raise DecodeError(f"pointers of 2**{pointer_log} bits")
    dump = Dump(version, target, 2 ** pointer_log // 8, reason)
    at = 12
    pointer = "<Q" if dump.pointer_bytes == 8 else "<I"
    while at < len(raw):
        kind = raw[at : at + 1]
        if kind == b"A":
            if dump.arch_version is not None:
                raise DecodeError("two architecture blocks")
            arch_version, length = struct.unpack_from("<HH", raw, at + 1)
            at += 5
            block = raw[at : at + length]
            if len(block) != length:
                raise DecodeError("an architecture block cut short")
            at += length
            layout = LAYOUTS.get((target, arch_version))
            if layout is None:
                raise DecodeError(f"no layout known for {TARGETS.get(target)} version {arch_version}")
            fmt, names = layout
            if struct.calcsize(fmt) != length:
                raise DecodeError(f"an architecture block of {length} bytes, where {struct.calcsize(fmt)} were expected")
            dump.arch_version = arch_version
            dump.registers = dict(zip(names, struct.unpack(fmt, block)))
        elif kind == b"M":
            (memory_version,) = struct.unpack_from("<H", raw, at + 1)
            if memory_version != 1:
                raise DecodeError(f"a memory block of version {memory_version}")
            at += 3
            (start,) = struct.unpack_from(pointer, raw, at)
            (end,) = struct.unpack_from(pointer, raw, at + dump.pointer_bytes)
            at += 2 * dump.pointer_bytes
            if end < start or at + end - start > len(raw):
                raise DecodeError(f"a memory block from {start:#x} to {end:#x} that isn't all there")
            dump.memory.append((start, raw[at : at + end - start]))
            at += end - start
        else:
            raise DecodeError(f"a block of kind {kind!r} at {at}")
    return dump


def describe(dump):
    lines = [
        f"target {TARGETS.get(dump.target, dump.target)}, {dump.pointer_bytes * 8}-bit, reason {REASONS.get(dump.reason, dump.reason)}",
    ]
    if dump.arch_version is None:
        lines.append("no registers")
    else:
        lines.append(f"registers, version {dump.arch_version}:")
        lines += [f"  {name:>6} {value:#0{2 + 2 * dump.pointer_bytes}x}" for name, value in dump.registers.items()]
    for start, data in dump.memory:
        lines.append(f"memory {start:#x} to {start + len(data):#x}, {len(data)} bytes")
    return "\n".join(lines)


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("log", help="what the console printed")
    parser.add_argument("--bin", help="write the raw dump here, for Zephyr's coredump_gdbserver.py")
    args = parser.parse_args()
    with open(args.log, errors="replace") as f:
        raw = from_console(f.read())
    if args.bin:
        with open(args.bin, "wb") as f:
            f.write(raw)
    print(describe(parse(raw)))
    return 0


if __name__ == "__main__":
    sys.exit(main())

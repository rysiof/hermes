"""Holds a core dump on an image's console to what the image said it would show.

An image under test prints, before it faults, lines of what its dump must have:

    HERMES-COREDUMP-EXPECT register s2=0x1234      a register's value, by its name in the dump
    HERMES-COREDUMP-EXPECT pc=hermes_coredump_fault_here   the PC is that symbol in the image
    HERMES-COREDUMP-EXPECT memory 0x80001000=6865   memory there holds those bytes
    HERMES-COREDUMP-EXPECT reason=0                 the header gives this reason

and then ends in a fatal error. Or it keeps the dump in flash, boots again, prints a line
`HERMES-COREDUMP-FROM-STORAGE` and the dump as it was kept, and ends well.

Three readers then have to agree with all of it, each on its own: `tools/coredump`'s decoder; Zephyr's
own `coredump_serial_log_parser.py` and parser, from `third_party/zephyr_coredump`, which has to make the
same raw dump of the console and the same registers of it; and GDB, through Zephyr's
`coredump_gdbserver.py`, which has to find the PC, the register holding the marker's address, and the
memory there. GDB is the host's own, which has every target this needs.
"""

import os
import re
import shutil
import subprocess
import sys
import tempfile

import coredump_decode
from elftools.elf.elffile import ELFFile

EXPECT_RE = re.compile(r"HERMES-COREDUMP-EXPECT (?:(register) (\w+)=(0x[0-9a-f]+)|(pc)=(\w+)|(memory) (0x[0-9a-f]+)=([0-9a-f]+)|(reason)=(\d+))")

# What an image prints before a dump it kept from an earlier boot, rather than one it's just made.
STORED_LINE = "HERMES-COREDUMP-FROM-STORAGE"

# Which target an ELF machine is, in a dump's header.
MACHINES = {"EM_RISCV": 4, "EM_AARCH64": 6, "EM_ARM": 3, "EM_X86_64": 2, "EM_386": 1, "EM_XTENSA": 5}

# Zephyr's gdbstubs number registers as GDB does, which isn't the order of a dump's block.
_RISCV = {name: index for index, name in enumerate(coredump_decode._RISCV)}
ZEPHYR_REGISTER_NUMBERS = {
    4: _RISCV,
    6: {**{f"x{i}": i for i in range(19)}, "fp": 29, "lr": 30, "sp": 31, "pc": 32},
    3: {**{f"r{i}": i for i in range(13)}, "sp": 13, "lr": 14, "pc": 15, "xpsr": 16},
    2: {
        "rax": 0, "rbx": 1, "rcx": 2, "rdx": 3, "rsi": 4, "rdi": 5, "rbp": 6, "rsp": 7,
        **{f"r{i}": i for i in range(8, 16)}, "rip": 16, "eflags": 17,
    },
    1: {"eax": 0, "ecx": 1, "edx": 2, "ebx": 3, "esp": 4, "ebp": 5, "esi": 6, "edi": 7, "eip": 8, "eflags": 9, "cs": 10},
    # As Zephyr's gdbstub has the dc233c's, which is the only Xtensa a dump here is for.
    5: {
        "pc": 0, "exccause": 93, "excvaddr": 99, "sar": 36, "ps": 42, "scompare1": 44,
        **{f"a{i}": 105 + i for i in range(16)}, "lbeg": 33, "lend": 34, "lcount": 35,
    },
}
# What GDB calls the PC, and the registers a dump calls otherwise.
GDB_NAMES = {2: {"pc": "rip"}, 1: {"pc": "eip"}, 6: {"lr": "x30", "fp": "x29"}}
# Targets no GDB on the host can read a dump of, and why. GDB numbers an Xtensa's registers by its core's
# configuration, built into it: Zephyr's SDK has one for the dc233c, and no GDB that's packaged does.
NO_GDB = {5: "no GDB on the host is built for the dc233c's Xtensa configuration, so only the two parsers read it"}


class Expectations:
    def __init__(self, output):
        self.registers = {}
        self.pc_symbol = None
        self.memory = []
        self.reason = None
        for m in EXPECT_RE.finditer(output):
            if m[1]:
                self.registers[m[2]] = int(m[3], 16)
            elif m[4]:
                self.pc_symbol = m[5]
            elif m[6]:
                self.memory.append((int(m[7], 16), bytes.fromhex(m[8])))
            elif m[9]:
                self.reason = int(m[10])

    def empty(self):
        return not (self.registers or self.pc_symbol or self.memory)


def symbol_address(image, name):
    with open(image, "rb") as f:
        elf = ELFFile(f)
        machine = elf["e_machine"]
        table = elf.get_section_by_name(".symtab")
        found = table.get_symbol_by_name(name) if table else None
        if not found:
            return machine, None
        return machine, found[0]["st_value"]


def check_dump(dump, expected, machine, pc_address, reader):
    """What's wrong with what one reader made of the dump."""
    problems = []
    if MACHINES.get(machine) != dump.target:
        problems.append(f"{reader}: the dump is for target {dump.target}, and the image is {machine}")
    if expected.reason is not None and dump.reason != expected.reason:
        problems.append(f"{reader}: reason {dump.reason}, expected {expected.reason}")
    if not dump.registers:
        problems.append(f"{reader}: no registers")
        return problems
    for name, value in expected.registers.items():
        if dump.registers.get(name) != value:
            problems.append(f"{reader}: {name} is {dump.registers.get(name)!r}, expected {value:#x}")
    if pc_address is not None:
        pc = dump.pc()
        # A Thumb symbol has its lowest bit set, which no PC has.
        if pc is None or pc & ~1 != pc_address & ~1:
            problems.append(f"{reader}: the PC is {pc!r}, expected {pc_address:#x}")
    for address, data in expected.memory:
        found = dump.read(address, len(data))
        if found != data:
            problems.append(f"{reader}: memory at {address:#x} is {found.hex() if found else None}, expected {data.hex()}")
    return problems


def zephyr_tools_dir():
    import coredump_parser

    return os.path.dirname(os.path.dirname(os.path.abspath(coredump_parser.__file__)))


def zephyr_reading(log_path, bin_path, image):
    """The dump as Zephyr's own tools have it: its serial log parser for the bytes, and its log parser and
    GDB stub for the registers and memory."""
    tools = zephyr_tools_dir()
    made = subprocess.run(
        [sys.executable, os.path.join(tools, "coredump_serial_log_parser.py"), log_path, bin_path],
        stdout=subprocess.PIPE,
        stderr=subprocess.STDOUT,
        text=True,
        env={**os.environ, "PYTHONPATH": os.pathsep.join(sys.path)},
    )
    print(made.stdout)
    if made.returncode != 0 or not os.path.exists(bin_path):
        return None, [f"Zephyr's serial log parser failed: {made.stdout!r}"]
    sys.path.insert(0, tools)
    import gdbstubs
    from coredump_parser.elf_parser import CoredumpElfFile
    from coredump_parser.log_parser import CoredumpLogFile

    log = CoredumpLogFile(bin_path)
    log.open()
    try:
        if not log.parse():
            return None, ["Zephyr's parser refused the dump"]
        elf = CoredumpElfFile(image)
        elf.open()
        try:
            if not elf.parse():
                return None, ["Zephyr's parser refused the image"]
            stub = gdbstubs.get_gdbstub(log, elf)
            if stub is None:
                return None, [f"Zephyr has no GDB stub for target {log.log_hdr['tgt_code']}"]
            target = log.log_hdr["tgt_code"]
            numbers = ZEPHYR_REGISTER_NUMBERS[target]
            reading = coredump_decode.Dump(
                log.log_hdr["hdr_version"], target, log.log_hdr["ptr_size"] // 8, log.log_hdr["reason"], log.get_arch_data()["hdr_ver"]
            )
            reading.registers = {name: stub.registers[number] for name, number in numbers.items() if number in stub.registers}
            if target == 2:
                reading.registers["pc"] = reading.registers.get("rip")
            if target == 1:
                reading.registers["pc"] = reading.registers.get("eip")
            reading.memory = [(region["start"], region["data"]) for region in log.get_memory_regions()]
            return reading, []
        finally:
            elf.close()
    finally:
        log.close()


# The ELF header's flag for RV32E's ABI, and where e_flags is in a 32-bit ELF header.
EF_RISCV_RVE = 0x8
E_FLAGS_32 = 0x24


def image_for_gdb(image, directory):
    """The image as GDB is given it. GDB 17 hangs once it's connected, on an RV32E image, whose
    description has x0 to x15 where Zephyr's block, and so its GDB stub's `g` packet, has all 33 slots:
    a copy without the RVE flag is read by RV32I's numbering, which is the block's."""
    with open(image, "rb") as f:
        data = bytearray(f.read())
    # Only a 32-bit ELF can be RV32E.
    if data[4] != 1:
        return image
    with open(image, "rb") as f:
        elf = ELFFile(f)
        if elf["e_machine"] != "EM_RISCV" or not elf["e_flags"] & EF_RISCV_RVE:
            return image
    flags = int.from_bytes(data[E_FLAGS_32 : E_FLAGS_32 + 4], "little") & ~EF_RISCV_RVE
    data[E_FLAGS_32 : E_FLAGS_32 + 4] = flags.to_bytes(4, "little")
    copy = os.path.join(directory, "image_rv32i.elf")
    with open(copy, "wb") as f:
        f.write(data)
    print("GDB is given the image without its RVE flag: see image_for_gdb")
    return copy


def gdb_reading(image, bin_path, target, expected, pc_address):
    """What GDB says, through Zephyr's GDB server: the PC, the registers, and memory."""
    if target in NO_GDB:
        print(f"Not read by GDB: {NO_GDB[target]}")
        return []
    gdb = shutil.which("gdb")
    if gdb is None:
        return ["GDB isn't on this host, and it's what a dump is for"]
    server = os.path.join(zephyr_tools_dir(), "coredump_gdbserver.py")
    python_path = os.pathsep.join(sys.path)
    names = GDB_NAMES.get(target, {})
    registers = sorted(expected.registers)
    commands = [
        "set pagination off",
        f"target remote | env PYTHONPATH={python_path} {sys.executable} {server} --pipe {image} {bin_path}",
        "info registers " + " ".join(names.get(name, name) for name in ["pc"] + registers),
        "bt 3",
    ] + [f"x/{len(data)}xb {address:#x}" for address, data in expected.memory]
    args = [gdb, "-batch", "-nx", image]
    for command in commands:
        args += ["-ex", command]
    ran = subprocess.run(args, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True, timeout=60)
    print("GDB, through Zephyr's coredump_gdbserver.py:\n" + ran.stdout)
    problems = []
    said = {}
    for line in ran.stdout.splitlines():
        if m := re.match(r"(\w+)\s+(0x[0-9a-f]+)", line):
            said[m[1]] = int(m[2], 16)
    for name in registers:
        gdb_name = names.get(name, name)
        if said.get(gdb_name) != expected.registers[name]:
            problems.append(f"GDB says {gdb_name} is {said.get(gdb_name)!r}, expected {expected.registers[name]:#x}")
    # GDB names the place by the function it's in, rather than by the label on the instruction.
    pc_name = names.get("pc", "pc")
    if pc_address is not None and (said.get(pc_name) or 0) & ~1 != pc_address & ~1:
        problems.append(f"GDB says {pc_name} is {said.get(pc_name)!r}, expected {expected.pc_symbol} at {pc_address:#x}")
    # `x/Nxb` prints lines of an address, maybe a symbol, and bytes.
    memory = {}
    for line in ran.stdout.splitlines():
        if m := re.match(r"(0x[0-9a-f]+)(?: <[^>]*>)?:\s+((?:0x[0-9a-f]{2}\s*)+)$", line):
            for offset, byte in enumerate(m[2].split()):
                memory[int(m[1], 16) + offset] = int(byte, 16)
    for address, data in expected.memory:
        seen = [memory.get(address + offset) for offset in range(len(data))]
        if seen != list(data):
            problems.append(f"GDB reads {seen} at {address:#x}, expected {data.hex()}")
    return problems


def verdict(image, output, status, success, timed_out):
    """The reasons a run that was to end in a core dump failed: empty if it passed."""
    problems = []
    if timed_out:
        problems.append("timed out")
    elif STORED_LINE in output:
        # The dump was kept, and this is a later boot printing it, which has to end well.
        if status != success:
            problems.append(f"exit status {status} after printing the stored dump, expected {success}")
    elif status == success:
        problems.append("the image ended well, when it was to end in a fatal error")
    expected = Expectations(output)
    if expected.empty():
        return problems + ["the image said nothing of what its dump would have"]
    try:
        raw = coredump_decode.from_console(output)
        ours = coredump_decode.parse(raw)
    except coredump_decode.DecodeError as error:
        return problems + [f"no dump to read: {error}"]
    print(coredump_decode.describe(ours))
    machine, pc_address = symbol_address(image, expected.pc_symbol) if expected.pc_symbol else (None, None)
    if expected.pc_symbol and pc_address is None:
        problems.append(f"no symbol {expected.pc_symbol} in the image")
    if machine is None:
        with open(image, "rb") as f:
            machine = ELFFile(f)["e_machine"]
    problems += check_dump(ours, expected, machine, pc_address, "tools/coredump")
    with tempfile.TemporaryDirectory() as directory:
        log_path = os.path.join(directory, "console.log")
        bin_path = os.path.join(directory, "dump.bin")
        with open(log_path, "w") as f:
            f.write(output)
        zephyr, zephyr_problems = zephyr_reading(log_path, bin_path, image)
        problems += zephyr_problems
        if zephyr is not None:
            with open(bin_path, "rb") as f:
                if f.read() != raw:
                    problems.append("Zephyr's serial log parser made other bytes of the console than tools/coredump")
            problems += check_dump(zephyr, expected, machine, pc_address, "Zephyr's parser")
            problems += gdb_reading(image_for_gdb(image, directory), bin_path, zephyr.target, expected, pc_address)
    return problems

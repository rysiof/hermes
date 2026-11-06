"""The decoder against dumps laid out by hand, and against Zephyr's own reading of the same bytes."""

import os
import struct
import tempfile
import unittest

import coredump_decode
from coredump_parser.log_parser import CoredumpLogFile


def riscv64_dump():
    header = b"ZE" + struct.pack("<HHBBI", 2, 4, 6, 0, 0)
    registers = struct.pack("<33Q", *(0x1000 + i for i in range(33)))
    arch = b"A" + struct.pack("<HH", 4, len(registers)) + registers
    memory = b"M" + struct.pack("<HQQ", 1, 0x8000_0000, 0x8000_0005) + b"hello"
    return header + arch + memory


def console(raw, per_line=32):
    lines = ["boot noise", "#CD:BEGIN#"]
    lines += ["#CD:" + raw[at : at + per_line].hex() for at in range(0, len(raw), per_line)]
    lines += ["#CD:END#", "PANIC: after"]
    return "\n".join(lines)


class DecodeTest(unittest.TestCase):
    def test_a_dump_on_the_console_comes_back_whole(self):
        raw = riscv64_dump()
        self.assertEqual(coredump_decode.from_console(console(raw, 7)), raw)

    def test_registers_are_named_as_risc_v_has_them(self):
        dump = coredump_decode.parse(riscv64_dump())
        self.assertEqual((dump.target, dump.pointer_bytes, dump.arch_version), (4, 8, 4))
        self.assertEqual(dump.registers["zero"], 0x1000)
        self.assertEqual(dump.registers["sp"], 0x1002)
        self.assertEqual(dump.registers["s2"], 0x1000 + 18)
        self.assertEqual(dump.pc(), 0x1000 + 32)
        self.assertEqual(dump.read(0x8000_0001, 3), b"ell")
        self.assertIsNone(dump.read(0x8000_0003, 3))

    def test_what_isnt_whole_is_refused(self):
        raw = riscv64_dump()
        for cut in (5, 12 + 3, len(raw) - 1):
            with self.assertRaises(coredump_decode.DecodeError):
                coredump_decode.parse(raw[:cut])
        with self.assertRaises(coredump_decode.DecodeError):
            coredump_decode.from_console("#CD:BEGIN#\n#CD:00\n#CD:ERROR CANNOT DUMP#")
        with self.assertRaises(coredump_decode.DecodeError):
            coredump_decode.from_console("#CD:BEGIN#\n#CD:00\n")
        with self.assertRaises(coredump_decode.DecodeError):
            coredump_decode.from_console(console(raw) + "\n" + console(raw))

    def test_zephyrs_parser_reads_the_same(self):
        raw = riscv64_dump()
        with tempfile.TemporaryDirectory() as directory:
            path = os.path.join(directory, "dump.bin")
            with open(path, "wb") as f:
                f.write(raw)
            log = CoredumpLogFile(path)
            log.open()
            self.assertTrue(log.parse())
            log.close()
        ours = coredump_decode.parse(raw)
        self.assertEqual(log.log_hdr["tgt_code"], ours.target)
        self.assertEqual(log.log_hdr["ptr_size"], 64)
        self.assertEqual(log.get_arch_data()["hdr_ver"], ours.arch_version)
        self.assertEqual(log.get_arch_data()["data"], struct.pack("<33Q", *ours.registers.values()))
        self.assertEqual([(m["start"], m["data"]) for m in log.get_memory_regions()], ours.memory)

    def zephyr_stub_registers(self, raw):
        """The registers Zephyr's GDB stub for the dump's target makes of it, by GDB's numbers."""
        from gdbstubs.arch.x86 import GdbStub_x86
        from gdbstubs.arch.xtensa import GdbStub_Xtensa

        with tempfile.TemporaryDirectory() as directory:
            path = os.path.join(directory, "dump.bin")
            with open(path, "wb") as f:
                f.write(raw)
            log = CoredumpLogFile(path)
            log.open()
            self.assertTrue(log.parse())
            # An image with nothing in it: only the registers are wanted here.
            class NoImage:
                def get_memory_regions(self):
                    return []

            stub = {1: GdbStub_x86, 5: GdbStub_Xtensa}[log.log_hdr["tgt_code"]](logfile=log, elffile=NoImage())
            log.close()
        return stub.registers

    def test_ia32s_registers_are_where_zephyrs_stub_has_them(self):
        header = b"ZE" + struct.pack("<HHBBI", 2, 1, 5, 0, 0)
        registers = struct.pack("<13I", *(0x100 + i for i in range(13)))
        dump = coredump_decode.parse(header + b"A" + struct.pack("<HH", 1, len(registers)) + registers)
        self.assertEqual((dump.target, dump.pointer_bytes), (1, 4))
        self.assertEqual(dump.pc(), 0x10A)
        theirs = self.zephyr_stub_registers(header + b"A" + struct.pack("<HH", 1, len(registers)) + registers)
        # GDB's i386 numbers: eax 0, ecx 1, edx 2, ebx 3, esp 4, ebp 5, esi 6, edi 7, eip 8, eflags 9, cs 10.
        for number, name in enumerate(["eax", "ecx", "edx", "ebx", "esp", "ebp", "esi", "edi", "eip", "eflags", "cs"]):
            self.assertEqual(theirs[number], dump.registers[name], name)

    def test_xtensas_registers_are_where_zephyrs_stub_has_them(self):
        header = b"ZE" + struct.pack("<HHBBI", 2, 5, 5, 0, 0)
        # The dc233c, block header version 2, toolchain 0; EXCCAUSE 0, an illegal instruction.
        values = [0x4000] + [0] + [0x4000 + i for i in range(2, 25)]
        block = struct.pack("<BHB25I", 6, 2, 0, *values)
        raw = header + b"A" + struct.pack("<HH", 1, len(block)) + block
        dump = coredump_decode.parse(raw)
        self.assertEqual(dump.pc(), 0x4000)
        self.assertEqual(dump.registers["a1"], 0x4000 + 7)
        theirs = self.zephyr_stub_registers(raw)
        # GdbRegDef_DC233C's numbers.
        numbers = {"pc": 0, "exccause": 93, "excvaddr": 99, "sar": 36, "ps": 42, "scompare1": 44, "lbeg": 33, "lend": 34, "lcount": 35}
        numbers.update({f"a{i}": 105 + i for i in range(16)})
        for name, number in numbers.items():
            self.assertEqual(theirs[number], dump.registers[name], name)


if __name__ == "__main__":
    unittest.main()

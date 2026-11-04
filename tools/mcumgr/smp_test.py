"""smp.py against the specifications' own examples: RFC 8949's Appendix A for CBOR, CRC-16/XMODEM's check
value, and the serial framing's rules."""

import base64
import struct
import unittest

import smp

# RFC 8949, Appendix A: (value, encoding).
APPENDIX_A = [
    (0, "00"),
    (1, "01"),
    (10, "0a"),
    (23, "17"),
    (24, "1818"),
    (25, "1819"),
    (100, "1864"),
    (1000, "1903e8"),
    (1000000, "1a000f4240"),
    (1000000000000, "1b000000e8d4a51000"),
    (18446744073709551615, "1bffffffffffffffff"),
    (-18446744073709551616, "3bffffffffffffffff"),
    (-1, "20"),
    (-10, "29"),
    (-100, "3863"),
    (-1000, "3903e7"),
    (False, "f4"),
    (True, "f5"),
    (None, "f6"),
    (b"", "40"),
    (b"\x01\x02\x03\x04", "4401020304"),
    ("", "60"),
    ("a", "6161"),
    ("IETF", "6449455446"),
    ('"\\', "62225c"),
    ("ü", "62c3bc"),
    ("水", "63e6b0b4"),
    ([], "80"),
    ([1, 2, 3], "83010203"),
    ([1, [2, 3], [4, 5]], "8301820203820405"),
    (list(range(1, 26)), "98190102030405060708090a0b0c0d0e0f101112131415161718181819"),
    ({}, "a0"),
    ({1: 2, 3: 4}, "a201020304"),
    ({"a": 1, "b": [2, 3]}, "a26161016162820203"),
    (["a", {"b": "c"}], "826161a161626163"),
    ({"a": "A", "b": "B", "c": "C", "d": "D", "e": "E"}, "a56161614161626142616361436164614461656145"),
]

# Only read.
READ_ONLY = [
    (0.0, "f90000"),
    (-0.0, "f98000"),
    (1.0, "f93c00"),
    (1.1, "fb3ff199999999999a"),
    (1.5, "f93e00"),
    (65504.0, "f97bff"),
    (100000.0, "fa47c35000"),
    (5.960464477539063e-8, "f90001"),
    (-4.0, "f9c400"),
    (float("inf"), "f97c00"),
    ("2013-03-21T20:04:00Z", "c074323031332d30332d32315432303a30343a30305a"),
    (b"\x01\x02\x03\x04\x05", "5f42010243030405ff"),
    ("streaming", "7f657374726561646d696e67ff"),
    ([], "9fff"),
    ([1, [2, 3], [4, 5]], "9f018202039f0405ffff"),
    ([1, [2, 3], [4, 5]], "83018202039f0405ff"),
    ({"a": 1, "b": [2, 3]}, "bf61610161629f0203ffff"),
    ({"Fun": True, "Amt": -2}, "bf6346756ef563416d7421ff"),
]


class Cbor(unittest.TestCase):
    def test_appendix_a_both_ways(self):
        for value, encoding in APPENDIX_A:
            with self.subTest(value=value):
                self.assertEqual(smp.dumps(value).hex(), encoding)
                self.assertEqual(smp.loads(bytes.fromhex(encoding)), value)

    def test_appendix_a_read(self):
        for value, encoding in READ_ONLY:
            with self.subTest(encoding=encoding):
                self.assertEqual(smp.loads(bytes.fromhex(encoding)), value)

    def test_not_well_formed(self):
        for encoding in ["1c", "ff", "18", "62e6", "a1", "8301"]:
            with self.subTest(encoding=encoding), self.assertRaises((smp.CborError, UnicodeDecodeError)):
                smp.loads(bytes.fromhex(encoding))


class Serial(unittest.TestCase):
    def test_crc_check_value(self):
        self.assertEqual(smp.crc16_xmodem(b"123456789"), 0x31C3)

    def test_header(self):
        data = smp.packet(smp.OP_WRITE, smp.GROUP_IMAGE, smp.IMAGE_UPLOAD, {"off": 0}, seq=7)
        self.assertEqual(data[:8], bytes([0x0A, 0, 0, 6, 0, 1, 7, 1]))
        parsed = smp.parse_packet(data)
        self.assertEqual((parsed["op"], parsed["version"], parsed["seq"], parsed["body"]), (2, 1, 7, {"off": 0}))

    def test_lines_obey_the_rules_and_come_back(self):
        for size in (1, 92, 93, 300, 4000):
            data = bytes(i * 7 & 0xFF for i in range(size))
            lines = smp.frames(data)
            raw = b""
            for index, line in enumerate(lines):
                self.assertLessEqual(len(line), smp.MAX_FRAME)
                self.assertTrue(line.endswith(b"\n"))
                self.assertEqual(line[:2], smp.FIRST if index == 0 else smp.CONTINUATION)
                raw += base64.b64decode(line[2:-1])
            self.assertEqual(struct.unpack(">H", raw[:2])[0], size + 2)
            self.assertEqual(raw[2:-2], data)
            self.assertEqual(struct.unpack(">H", raw[-2:])[0], smp.crc16_xmodem(data))
            reassembler = smp.Reassembler()
            results = [reassembler.feed(line) for line in lines]
            self.assertEqual(results[:-1], [None] * (len(lines) - 1))
            self.assertEqual(results[-1], data)

    def test_damage_is_seen(self):
        lines = smp.frames(b"x" * 200)
        reassembler = smp.Reassembler()
        changed = bytearray(lines[1])
        changed[5] = ord("A") if changed[5] != ord("A") else ord("B")
        reassembler.feed(lines[0])
        reassembler.feed(bytes(changed))
        with self.assertRaises(smp.CborError):
            reassembler.feed(lines[2])
        self.assertIsNone(reassembler.feed(b"plain text"))


class Images(unittest.TestCase):
    def test_hash_and_version_from_the_layout(self):
        body = b"\x55" * 100
        header = struct.pack("<IIHHIIBBHII", 0x96F3B83D, 0x40000000, 32, 0, len(body), 0x20, 1, 2, 3, 4, 0)
        digest = bytes(range(32))
        tlvs = struct.pack("<HH", 0x6907, 4 + 4 + 32 + 4 + 4) + struct.pack("<HH", 0x01, 4) + b"keyh" + struct.pack("<HH", 0x10, 32) + digest
        image = header + body + tlvs
        self.assertEqual(smp.image_hash(image), digest)
        self.assertEqual(smp.image_version(image), "1.2.3.4")


if __name__ == "__main__":
    unittest.main()

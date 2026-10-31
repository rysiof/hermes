"""Tests of the decoder. Bytes here match those in kcore's tests, which is what keeps the two sides
of the format together, and the rest of the proof is in tests/logging, where a real image's output
has to decode to exact text."""

import base64
import binascii
import random
import struct
import unittest

import log_decode as ld


def frame(record, prefix="HLOG1:"):
    return f"{prefix}{base64.b64encode(record).decode()}*{binascii.crc_hqx(record, 0):04x}"


def site_entry(site, level, line, module, file, text):
    strings = module.encode() + file.encode() + text.encode()
    body = struct.pack("<IBIBHH", site, level, line, len(module), len(file), len(text.encode())) + strings
    return b"HD\x01" + struct.pack("<H", 5 + len(body)) + body


def image_entry(hz=1000, version=1):
    return b"HD\x02" + struct.pack("<HIB", 10, hz, version)


def dictionary(*entries):
    return ld.parse_dictionary(b"".join(entries))


class ValuesAgreeWithKcore(unittest.TestCase):
    def test_ids(self):
        self.assertEqual(ld.module_id("sensor"), 0xB5CD)
        self.assertEqual(ld.site_id("sensor", "main.rs", 12, "x={}"), 0xC1E95364)

    def test_text_record(self):
        record = ld.decode_record(bytes([0x0C, 3, 0xD2, 0x09, 1]) + b"m" + b"hi")
        self.assertEqual((record.kind, record.level, record.thread, record.ticks), (0, 3, 3, 1234))
        self.assertEqual((record.module, record.message), ("m", "hi"))
        self.assertFalse(record.from_isr)
        self.assertFalse(record.truncated)

    def test_dictionary_record(self):
        record = ld.decode_record(
            bytes(
                [
                    0x09, 3, 0xD2, 0x09, 0x34, 0x12, 0xEF, 0xBE, 0xAD, 0xDE,
                    1, 0xAC, 0x02,
                    4, 1,
                    6, 1,
                    7, 0xE9, 0x01,
                    8, 2, ord("a"), ord("b"),
                    2, 0xFF, 0x01,
                    3, 4,
                    5, 5,
                ]
            )
        )
        self.assertEqual((record.module_id, record.site, record.level), (0x1234, 0xDEADBEEF, 2))
        self.assertEqual(
            record.args,
            [
                ("uint", 64, 300),
                ("int", 32, -1),
                ("bool", 0, True),
                ("char", 0, "é"),
                ("str", 0, "ab"),
                ("int", 8, -128),
                ("int", 16, 2),
                ("int", 64, -3),
            ],
        )

    def test_drops(self):
        record = ld.decode_record(bytes([0x02, 3, 0xD2, 0x09, 0xAC, 0x02]))
        self.assertEqual(record.count, 300)

    def test_frames(self):
        self.assertEqual(ld.parse_frame("HLOG1:*0000"), ("HLOG1:", b""))
        self.assertEqual(binascii.crc_hqx(b"123456789", 0), 0x31C3)
        self.assertEqual(ld.parse_frame("x " + frame(b"foo") + " y"), ("HLOG1:", b"foo"))

    def test_telemetry(self):
        reply = bytes(
            [0x54, 0x48, 1, 1, 9, 0, 2, 0, 2, 0]
            + [1, 6]
            + list(b"net.rx")
            + [0x2C, 1, 0, 0, 0, 0, 0, 0]
            + [2, 1]
            + list(b"q")
            + [255] * 8
        )
        decoded = ld.decode_telemetry(reply)
        self.assertEqual((decoded["total"], decoded["next"]), (9, 2))
        self.assertEqual(decoded["entries"], [("counter", "net.rx", 300), ("gauge", "q", 2**64 - 1)])


def rust(spec, value):
    return ld.format_arg(spec, value)


U = lambda v: ("uint", 64, v)
I8 = lambda v: ("int", 8, v)
I32 = lambda v: ("int", 32, v)
S = lambda v: ("str", 0, v)
B = lambda v: ("bool", 0, v)
C = lambda v: ("char", 0, v)


class FormattingAgreesWithRust(unittest.TestCase):
    # Each expected value here is what format!() prints, as tests/logging proves on real images.
    def test_integers(self):
        for spec, value, expected in [
            ("", U(42), "42"),
            ("?", U(42), "42"),
            ("x", U(255), "ff"),
            ("X", U(255), "FF"),
            ("b", U(5), "101"),
            ("o", U(8), "10"),
            ("#x", U(255), "0xff"),
            ("#X", U(255), "0xFF"),
            ("#b", U(5), "0b101"),
            ("#o", U(8), "0o10"),
            ("08x", U(255), "000000ff"),
            ("#010x", U(255), "0x000000ff"),
            ("5", U(42), "   42"),
            ("<5", U(42), "42   "),
            ("^5", U(42), " 42  "),
            ("^6", U(42), "  42  "),
            (">5", U(42), "   42"),
            ("*^5", U(42), "*42**"),
            ("05", U(42), "00042"),
            ("05", I32(-42), "-0042"),
            ("+", U(42), "+42"),
            ("+", I32(-42), "-42"),
            ("+05", U(42), "+0042"),
            ("<05", U(42), "00042"),
            ("", I32(-1), "-1"),
            ("x", I32(-1), "ffffffff"),
            ("x", I8(-1), "ff"),
            ("b", I8(-2), "11111110"),
            ("#x", I8(-1), "0xff"),
            ("+x", U(255), "+ff"),
            ("", U(2**64 - 1), "18446744073709551615"),
        ]:
            self.assertEqual(rust(spec, value), expected, (spec, value))

    def test_strings(self):
        for spec, value, expected in [
            ("", S("ab"), "ab"),
            ("5", S("ab"), "ab   "),
            (">5", S("ab"), "   ab"),
            ("^5", S("ab"), " ab  "),
            ("-<5", S("ab"), "ab---"),
            ("05", S("ab"), "ab   "),
            ("1", S("abc"), "abc"),
            ("?", S('a"b\n\t\\'), '"a\\"b\\n\\t\\\\"'),
            ("?", S("it's"), '"it\'s"'),
            ("?", S("\x01"), '"\\u{1}"'),
        ]:
            self.assertEqual(rust(spec, value), expected, (spec, value))

    def test_others(self):
        for spec, value, expected in [
            ("", B(True), "true"),
            ("", B(False), "false"),
            ("?", B(True), "true"),
            ("6", B(True), "true  "),
            (">6", B(True), "  true"),
            ("", C("x"), "x"),
            ("3", C("x"), "x  "),
            (">3", C("x"), "  x"),
            ("?", C("x"), "'x'"),
            ("?", C("'"), "'\\''"),
            ("?", C('"'), "'\"'"),
        ]:
            self.assertEqual(rust(spec, value), expected, (spec, value))

    def test_nonsense_is_refused(self):
        for spec, value in [(".3", U(1)), ("e", U(1)), ("x", S("a")), ("x", B(True)), ("q", U(1))]:
            with self.assertRaises(ld.DecodeError, msg=(spec, value)):
                rust(spec, value)

    def test_whole_messages(self):
        self.assertEqual(ld.format_message("a={} b={:x}", [U(1), U(255)]), "a=1 b=ff")
        self.assertEqual(ld.format_message("{{}} {{{}}}", [U(1)]), "{} {1}")
        self.assertEqual(ld.format_message("{}", []), "<?>")
        self.assertEqual(ld.format_message("{} {}", [U(1)]), "1 <?>")
        for text, args in [("}", []), ("{", []), ("{0}", [U(1)]), ("no places", [U(1)])]:
            with self.assertRaises(ld.DecodeError, msg=text):
                ld.format_message(text, args)


class Dictionaries(unittest.TestCase):
    def test_entries_are_read_past_padding(self):
        d = dictionary(image_entry(100), b"\0\0\0", site_entry(7, 3, 12, "m", "f.rs", "x={}"))
        self.assertEqual(d.tick_hz, 100)
        self.assertEqual(d.sites[7], ld.Site(7, 3, 12, "m", "f.rs", "x={}"))
        self.assertEqual(d.modules[ld.module_id("m")], "m")

    def test_identical_entries_are_one(self):
        entry = site_entry(7, 3, 12, "m", "f.rs", "x={}")
        self.assertEqual(len(dictionary(entry, entry).sites), 1)

    def test_different_sites_with_one_number_are_refused(self):
        with self.assertRaisesRegex(ld.DecodeError, "share number"):
            dictionary(site_entry(7, 3, 12, "m", "f.rs", "x"), site_entry(7, 3, 13, "m", "f.rs", "y"))

    def test_damage_is_refused(self):
        good = site_entry(7, 3, 12, "m", "f.rs", "x={}")
        for damaged in [
            b"junk",
            b"HD",
            good[:-1],
            good[:6],
            b"HD\x09" + good[3:],
            image_entry(version=2),
            b"HD\x02" + struct.pack("<H", 4),
            good[:5] + b"\xff" + good[6:] if False else good[:17] + b"\xff\xff" + good[19:],
            good[:-4] + b"\xff\xff\xff\xff",
        ]:
            with self.assertRaises(ld.DecodeError, msg=damaged):
                ld.parse_dictionary(damaged)


class WholeStreams(unittest.TestCase):
    DICT = None

    def setUp(self):
        self.module = "sensor"
        self.site = ld.site_id(self.module, "m.rs", 5, "x={} {:x}")
        self.dict = dictionary(image_entry(1000), site_entry(self.site, 3, 5, self.module, "m.rs", "x={} {:x}"))

    def record(self, *args, thread=3, ticks=61234, isr=False, level=3):
        data = bytes([1 | level << 2 | (0x20 if isr else 0), thread]) + self._varint(ticks)
        data += struct.pack("<HI", ld.module_id(self.module), self.site) + b"".join(args)
        return data

    @staticmethod
    def _varint(value):
        out = bytearray()
        while True:
            low = value & 0x7F
            value >>= 7
            out.append(low | (0x80 if value else 0))
            if not value:
                return bytes(out)

    def uint(self, value):
        return bytes([ld.TAG_UINT]) + self._varint(value)

    def test_decoded_lines_are_what_the_image_would_print(self):
        line = frame(self.record(self.uint(5), self.uint(255)))
        self.assertEqual(ld.decode_stream(line, self.dict).lines, ["[00061.234] <inf> t3 sensor: x=5 ff"])

    def test_interrupts_show(self):
        line = frame(self.record(self.uint(5), self.uint(255), isr=True))
        self.assertEqual(ld.decode_stream(line, self.dict).lines, ["[00061.234] <inf> isr sensor: x=5 ff"])

    def test_times_and_threads_can_be_left_out_of_both_kinds_of_line(self):
        stream = "\n".join(
            [
                frame(self.record(self.uint(5), self.uint(255))),
                "[00001.000] <wrn> t7 m: text",
                "[00001.000] --- 3 messages dropped ---",
            ]
        )
        self.assertEqual(
            ld.decode_stream(stream, self.dict, show_time=False, show_thread=False).lines,
            ["<inf> sensor: x=5 ff", "<wrn> m: text", "--- 3 messages dropped ---"],
        )

    def test_text_records_need_no_dictionary(self):
        record = bytes([0x0C, 3, 0xD2, 0x09, 1]) + b"m" + b"hi"
        self.assertEqual(ld.decode_stream(frame(record), None).lines, ["[00001.234] <inf> t3 m: hi"])

    def test_drops_show(self):
        record = bytes([0x02, 3, 0xD2, 0x09, 0xAC, 0x02])
        self.assertEqual(ld.decode_stream(frame(record), None).lines, ["[00001.234] --- 300 messages dropped ---"])

    def test_truncation_shows(self):
        data = self.record(self.uint(5))
        data = bytes([data[0] | 0x40]) + data[1:]
        self.assertEqual(ld.decode_stream(frame(data), self.dict).lines, ["[00061.234] <inf> t3 sensor: x=5 <?> <truncated>"])

    def test_frames_survive_other_text(self):
        record = self.record(self.uint(5), self.uint(255))
        stream = f"HERMES-CASE name=x result=PASS\nhalf a line {frame(record)}\nmore\n"
        self.assertEqual(
            ld.decode_stream(stream, self.dict).lines,
            ["HERMES-CASE name=x result=PASS", "[00061.234] <inf> t3 sensor: x=5 ff", "more"],
        )
        self.assertEqual(ld.decode_stream(stream, self.dict, only_logs=True).lines, ["[00061.234] <inf> t3 sensor: x=5 ff"])

    def test_a_wrong_checksum_is_refused_however_good_the_record_looks(self):
        record = self.record(self.uint(5), self.uint(255))
        good = frame(record)
        wrong = (binascii.crc_hqx(record, 0) ^ 1)
        line = f"{good.split('*')[0]}*{wrong:04x}"
        with self.assertRaisesRegex(ld.DecodeError, "checksum"):
            ld.parse_frame(line)
        self.assertEqual(ld.decode_stream(line, self.dict).damaged, 1)

    def test_a_log_line_quoting_a_frame_stays_a_line(self):
        record = self.record(self.uint(5), self.uint(255))
        line = f"[00001.000] <inf> t3 evil: {frame(record)}"
        self.assertEqual(ld.decode_stream(line, self.dict).lines, [line])
        self.assertEqual(ld.decode_stream(line, self.dict).damaged, 0)

    def test_damage_costs_only_its_own_line(self):
        record = self.record(self.uint(5), self.uint(255))
        good = frame(record)
        damaged = good[:10] + ("A" if good[10] != "A" else "B") + good[11:]
        unknown = frame(self.record(self.uint(5), self.uint(255), level=2))
        wrong_site = bytearray(record)
        wrong_site[7] ^= 1
        result = ld.decode_stream("\n".join([good, damaged, "HLOG1:!!", unknown, frame(bytes(wrong_site)), good]), self.dict)
        self.assertEqual(result.damaged, 4)
        self.assertEqual(result.lines[0], result.lines[5])
        for line in result.lines[1:5]:
            self.assertTrue(line.startswith("<damaged"), line)

    def test_a_dictionary_record_without_a_dictionary_is_only_damage(self):
        result = ld.decode_stream(frame(self.record(self.uint(5))), None)
        self.assertEqual(result.damaged, 1)

    def test_a_record_from_another_image_is_noticed(self):
        record = bytearray(self.record(self.uint(5)))
        record[3] ^= 0xFF  # Its module.
        self.assertEqual(ld.decode_stream(frame(bytes(record)), self.dict).damaged, 1)

    def test_telemetry_frames_are_collected(self):
        reply = bytes([0x54, 0x48, 1, 1, 1, 0, 0xFF, 0xFF, 1, 0, 1, 1, ord("a")] + [5] + [0] * 7)
        result = ld.decode_stream(frame(reply, "HTEL1:"), None)
        self.assertEqual(ld.render_telemetry(result.telemetry), ["a counter 5"])
        self.assertEqual(result.lines, [])


class Damage(unittest.TestCase):
    def setUp(self):
        self.rng = random.Random(1)

    def good_records(self):
        return [
            bytes([0x0C, 3, 0xD2, 0x09, 1]) + b"m" + "hï".encode(),
            bytes([0x02, 3, 0xD2, 0x09, 0xAC, 0x02]),
            bytes(
                [0x09, 3, 0xD2, 0x09, 0x34, 0x12, 0xEF, 0xBE, 0xAD, 0xDE, 1, 0xAC, 0x02, 4, 1, 6, 1, 7, 0xE9, 0x01, 8, 2, 97, 98]
            ),
        ]

    def try_record(self, data):
        # Only what's been named as the way to fail may come out.
        try:
            ld.render_record(ld.decode_record(data), None)
        except ld.DecodeError:
            pass

    def test_random_bytes(self):
        for _ in range(20000):
            self.try_record(self.rng.randbytes(self.rng.randrange(32)))

    def test_damaged_records(self):
        for original in self.good_records():
            for _ in range(5000):
                data = bytearray(original)
                for _ in range(1 + self.rng.randrange(4)):
                    data[self.rng.randrange(len(data))] = self.rng.randrange(256)
                self.try_record(bytes(data[: self.rng.randrange(len(data) + 1)]))
                self.try_record(bytes(data))

    def test_random_lines(self):
        alphabet = "HLOG1:ABCxyz09+/=*\n\xff"
        for _ in range(5000):
            line = "HLOG1:" + "".join(self.rng.choice(alphabet) for _ in range(self.rng.randrange(40)))
            ld.decode_stream(line, None)

    def test_random_dictionaries(self):
        good = image_entry() + site_entry(7, 3, 12, "m", "f.rs", "x={}")
        for _ in range(5000):
            data = bytearray(good)
            for _ in range(1 + self.rng.randrange(4)):
                data[self.rng.randrange(len(data))] = self.rng.randrange(256)
            try:
                ld.parse_dictionary(bytes(data[: self.rng.randrange(len(data) + 1)]))
            except ld.DecodeError:
                pass

    def test_random_telemetry(self):
        good = bytes([0x54, 0x48, 1, 1, 1, 0, 0xFF, 0xFF, 1, 0, 1, 1, ord("a")] + [5] + [0] * 7)
        for _ in range(5000):
            data = bytearray(good)
            for _ in range(1 + self.rng.randrange(4)):
                data[self.rng.randrange(len(data))] = self.rng.randrange(256)
            try:
                ld.decode_telemetry(bytes(data[: self.rng.randrange(len(data) + 1)]))
            except ld.DecodeError:
                pass

    def test_elf_nonsense(self):
        for data in [b"", b"\x7fELF", b"\x7fELF" + bytes(60), bytes(100), self.rng.randbytes(200), b"\x7fELF\x02\x01" + bytes(100)]:
            try:
                ld.elf_sections(data)
                ld.elf_segments(data)
            except ld.DecodeError:
                pass

    def test_exact_messages_for_each_kind(self):
        for data, message in [
            (b"", "ends early"),
            (bytes([0x80, 0, 0]), "later version"),
            (bytes([0x03, 0, 0]), "unknown kind"),
            (bytes([0x00, 0, 0, 0]), "unknown level"),
            (bytes([0x02 | 3 << 2, 0, 0, 1]), "level on a report"),
            (bytes([0x02, 0, 0, 1, 1]), "after the end"),
            (bytes([0x02, 0xFF, 0xFF, 0x7F, 0, 1]), "thread"),
        ]:
            with self.assertRaisesRegex(ld.DecodeError, message):
                ld.decode_record(data)


if __name__ == "__main__":
    unittest.main()

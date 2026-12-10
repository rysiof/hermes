"""The reader against Zephyr's own metadata, with streams laid out by hand from it."""

import os
import struct
import unittest

import ctf_peer
import ctf_read


def _runfile(path):
    for root in (os.environ.get("TEST_SRCDIR", ""), "."):
        for prefix in ("_main", ""):
            candidate = os.path.join(root, prefix, path)
            if os.path.exists(candidate):
                return candidate
    raise FileNotFoundError(path)


with open(_runfile("third_party/zephyr_ctf/metadata"), encoding="utf-8") as _f:
    METADATA = _f.read()


def header(timestamp, number):
    return struct.pack("<QH", timestamp, number)


def name(text):
    return text.encode().ljust(20, b"\0")


class ReaderTest(unittest.TestCase):
    def test_zephyrs_metadata_is_read_whole(self):
        metadata = ctf_read.Metadata(METADATA)
        self.assertEqual(metadata.byte_order, "little")
        self.assertEqual([field for field, _ in metadata.header], ["timestamp", "id"])
        self.assertEqual(metadata.events[0x11][0], "thread_switched_in")
        self.assertEqual(metadata.events[0x62][0], "named_event")
        self.assertEqual([f for f, _ in metadata.events[0x26][1]], ["id", "timeout", "ret"])
        self.assertGreater(len(metadata.events), 300)

    def test_events_decode_by_their_fields(self):
        data = (
            header(10, 0x10)
            + struct.pack("<I", 7)
            + name("worker")
            + header(11, 0x1B)
            + header(12, 0x26)
            + struct.pack("<IIi", 0x2000, 0xFFFFFFFF, -16)
            + header(13, 0x62)
            + name("start")
            + struct.pack("<II", 1, 2)
        )
        events = ctf_read.read(METADATA, data)
        self.assertEqual(
            events,
            [
                (10, "thread_switched_out", {"thread_id": 7, "name": "worker"}),
                (11, "isr_enter", {}),
                (12, "semaphore_take_exit", {"id": 0x2000, "timeout": 0xFFFFFFFF, "ret": -16}),
                (13, "named_event", {"name": "start", "arg0": 1, "arg1": 2}),
            ],
        )

    def test_a_short_event_or_an_unknown_id_is_an_error(self):
        whole = header(1, 0x22) + struct.pack("<I", 5)
        with self.assertRaisesRegex(ctf_read.CtfError, "cut short"):
            ctf_read.read(METADATA, whole[:-1])
        with self.assertRaisesRegex(ctf_read.CtfError, "unknown event id"):
            ctf_read.read(METADATA, header(1, 0x7FFF))

    def test_metadata_that_isnt_tsdl_is_refused(self):
        with self.assertRaises(ctf_read.CtfError):
            ctf_read.Metadata("event { name = x; id = 1; fields := struct { nosuch_t a; }; };")


class JudgeTest(unittest.TestCase):
    EVENTS = [
        (1, "thread_switched_in", {"thread_id": 3, "name": "worker"}),
        (2, "semaphore_take_enter", {"id": 9, "timeout": 0}),
        (3, "thread_switched_out", {"thread_id": 3, "name": "worker"}),
    ]

    def test_expectations_in_order_with_bound_values(self):
        expect = [
            ctf_peer.parse_expectation("thread_switched_in name=worker thread_id=@w"),
            ctf_peer.parse_expectation("semaphore_take_enter id=9"),
            ctf_peer.parse_expectation("thread_switched_out thread_id=@w"),
        ]
        self.assertEqual(ctf_peer.judge(self.EVENTS, expect, 3), [])

    def test_out_of_order_or_a_rebound_value_fails(self):
        backwards = [
            ctf_peer.parse_expectation("semaphore_take_enter"),
            ctf_peer.parse_expectation("thread_switched_in"),
        ]
        self.assertTrue(ctf_peer.judge(self.EVENTS, backwards, 1))
        rebound = [
            ctf_peer.parse_expectation("thread_switched_in thread_id=@w"),
            ctf_peer.parse_expectation("semaphore_take_enter id=@w"),
        ]
        self.assertTrue(ctf_peer.judge(self.EVENTS, rebound, 1))

    def test_time_going_back_fails(self):
        events = [(5, "isr_enter", {}), (4, "isr_exit", {})]
        self.assertTrue(ctf_peer.judge(events, [], 1))

    def test_time_standing_still_fails(self):
        events = [(5, "isr_enter", {}), (5, "isr_exit", {})]
        self.assertTrue(ctf_peer.judge(events, [], 1))


if __name__ == "__main__":
    unittest.main()

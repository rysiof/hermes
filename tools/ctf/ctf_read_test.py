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


def event(timestamp, number, fields=b""):
    """An event in a packet of its own, as Zephyr's are: stream 0, the packet's size in bits, then the event."""
    body = struct.pack("<QH", timestamp, number) + fields
    return struct.pack("<HH", 0, (4 + len(body)) * 8) + body


def name(text):
    return text.encode().ljust(20, b"\0")


class ReaderTest(unittest.TestCase):
    def test_zephyrs_metadata_is_read_whole(self):
        metadata = ctf_read.Metadata(METADATA)
        self.assertEqual(metadata.byte_order, "little")
        self.assertEqual([field for field, _ in metadata.header], ["timestamp", "id"])
        self.assertEqual([field for field, _ in metadata.packet_header], ["stream_id"])
        self.assertEqual([field for field, _ in metadata.packet_context], ["packet_size"])
        self.assertEqual(metadata.events[0x11][0], "thread_switched_in")
        self.assertEqual(metadata.events[0x62][0], "named_event")
        self.assertEqual([f for f, _ in metadata.events[0x26][1]], ["id", "timeout", "ret"])
        self.assertGreater(len(metadata.events), 300)

    def test_events_decode_by_their_fields(self):
        data = (
            event(10, 0x10, struct.pack("<I", 7) + name("worker"))
            + event(11, 0x1B)
            + event(12, 0x26, struct.pack("<IIi", 0x2000, 0xFFFFFFFF, -16))
            + event(13, 0x62, name("start") + struct.pack("<II", 1, 2))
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
        whole = event(1, 0x22, struct.pack("<I", 5))
        with self.assertRaisesRegex(ctf_read.CtfError, "doesn't fit"):
            ctf_read.read(METADATA, whole[:-1])
        with self.assertRaisesRegex(ctf_read.CtfError, "unknown event id"):
            ctf_read.read(METADATA, event(1, 0x7FFF))

    def test_a_packet_size_that_isnt_its_events_is_an_error(self):
        whole = bytearray(event(1, 0x22, struct.pack("<I", 5)))
        # In bytes rather than bits, as if the 8 were forgotten.
        bad = bytes(whole[:2]) + struct.pack("<H", len(whole)) + bytes(whole[4:])
        with self.assertRaises(ctf_read.CtfError):
            ctf_read.read(METADATA, bad)
        # Two bytes longer than its event: the next event would start inside it.
        longer = bytes(whole[:2]) + struct.pack("<H", (len(whole) + 2) * 8) + bytes(whole[4:]) + b"\0\0"
        with self.assertRaises(ctf_read.CtfError):
            ctf_read.read(METADATA, longer)
        with self.assertRaisesRegex(ctf_read.CtfError, "size of 3 bits"):
            ctf_read.read(METADATA, struct.pack("<HH", 0, 3) + bytes(whole[4:]))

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

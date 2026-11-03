"""That kcore's messages are what the generator makes of the XML now, and that what it makes is right."""

import os
import unittest
import xml.etree.ElementTree as ET

import mavgen

HERE = os.path.dirname(os.path.abspath(__file__))


def runfile(path):
    root = os.environ.get("TEST_SRCDIR")
    if root:
        return os.path.join(root, os.environ["TEST_WORKSPACE"], path)
    return os.path.join(HERE, "..", "..", path)


XML = runfile("tools/mavgen/messages.xml")


class Generated(unittest.TestCase):
    def test_the_checked_in_rust_is_what_the_xml_makes(self):
        with open(runfile("kernel/kcore/src/mavlink/messages.rs"), encoding="utf-8") as f:
            checked_in = f.read()
        self.assertEqual(
            checked_in,
            mavgen.generate(XML),
            "run tools/mavgen/mavgen.py tools/mavgen/messages.xml > kernel/kcore/src/mavlink/messages.rs",
        )


class Definitions(unittest.TestCase):
    def messages(self):
        return {m.name: m for m in (mavgen.Message(e) for e in ET.parse(XML).getroot().iter("message"))}

    def test_crc_extra_and_lengths_are_pymavlinks(self):
        # As pymavlink 2.4.50's generated common dialect has them: CRC_EXTRA, then payload with and without extensions.
        expected = {
            "HEARTBEAT": (50, 9, 9),
            "SYS_STATUS": (124, 43, 31),
            "PARAM_REQUEST_READ": (214, 20, 20),
            "PARAM_REQUEST_LIST": (159, 2, 2),
            "PARAM_VALUE": (220, 25, 25),
            "PARAM_SET": (168, 23, 23),
            "ATTITUDE": (39, 28, 28),
            "GLOBAL_POSITION_INT": (104, 28, 28),
            "RC_CHANNELS": (118, 42, 42),
            "COMMAND_LONG": (152, 33, 33),
            "COMMAND_ACK": (143, 10, 3),
        }
        got = {name: (m.crc_extra, m.length, m.base_length) for name, m in self.messages().items()}
        self.assertEqual(got, expected)

    def test_wire_order_is_by_size_with_extensions_left_where_they_are(self):
        ack = self.messages()["COMMAND_ACK"]
        self.assertEqual(
            [f.name for f in ack.wire],
            ["command", "result", "progress", "result_param2", "target_system", "target_component"],
        )
        value = self.messages()["PARAM_VALUE"]
        self.assertEqual([f.name for f in value.wire], ["param_value", "param_count", "param_index", "param_id", "param_type"])

    def test_x25_check_value(self):
        self.assertEqual(mavgen.x25(b"123456789"), 0x6F91)


if __name__ == "__main__":
    unittest.main()

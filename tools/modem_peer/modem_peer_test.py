"""The peers' own framing, against the specifications' numbers, so that a test that passes isn't two of our
mistakes agreeing."""

import unittest

import ppp


class PppFraming(unittest.TestCase):
    def test_fcs_is_rfc_1662s(self):
        # CRC-16/X-25's catalogue check value, which is RFC 1662's FCS of "123456789".
        self.assertEqual(ppp.fcs16(b"123456789") ^ 0xFFFF, 0x906E)

    def test_round_trip_with_every_byte(self):
        data = bytes(range(256))
        for accm in (0, 0xFFFFFFFF, 0x000A0000):
            frames = ppp.Decoder().feed(ppp.encode(ppp.IPV4, data, accm=accm))
            self.assertEqual(frames, [(ppp.IPV4, data)])

    def test_a_bad_fcs_is_dropped(self):
        decoder = ppp.Decoder()
        self.assertEqual(decoder.feed(ppp.encode(ppp.LCP, b"\x09\x01\x00\x08abcd", corrupt=True)), [])
        self.assertEqual(decoder.bad_fcs, 1)


if __name__ == "__main__":
    unittest.main()

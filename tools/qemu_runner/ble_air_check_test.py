"""ble_air_check.py against connections made up here: one as the specification has it, and each way it can be wrong."""

import unittest

import ble_air_check as air

ADV = (0x8E89BED6).to_bytes(4, "little")
AA = 0x50654A1B
INTERVAL = 24
MASTER_ADDR = bytes([1, 2, 3, 4, 5, 0xC2])
SLAVE_ADDR = bytes([6, 5, 4, 3, 2, 0xC1])
CHM = 0x1FFFFFFFFF
HOP = 7


def mhz(channel):
    if channel == 37:
        return 2402
    if channel == 38:
        return 2426
    if channel == 39:
        return 2480
    return 2404 + 2 * channel if channel <= 10 else 2428 + 2 * (channel - 11)


def line(time, sender, channel, aa, header, payload=b""):
    frame = aa + bytes([header, len(payload)]) + payload + bytes(8)
    return f"{time} {sender}:sysbus.radio {mhz(channel)} {frame.hex()}"


def connection(csa2=True, events=30, wrong_channel_at=None, stuck_sn_at=None):
    chsel = 0x20 if csa2 else 0
    lines = [line(1000, "slave", 37, ADV, 0x40 | chsel, SLAVE_ADDR + bytes([2, 1, 6]))]
    ll = AA.to_bytes(4, "little") + bytes([0x12, 0x34, 0x56, 2]) + (0).to_bytes(2, "little") + INTERVAL.to_bytes(2, "little")
    ll += (0).to_bytes(2, "little") + (100).to_bytes(2, "little") + CHM.to_bytes(5, "little") + bytes([HOP | 5 << 5])
    lines.append(line(1300, "master", 37, ADV, 0x05 | 0xC0 | chsel, MASTER_ADDR + SLAVE_ADDR + ll))
    anchor = 1300 + 352 + 1250 + 500
    last = 0
    aa = AA.to_bytes(4, "little")
    sn = {"master": 0, "slave": 0}
    nesn = {"master": 0, "slave": 0}
    for n in range(events):
        if csa2:
            channel = air.csa2(n, AA, CHM)
        else:
            channel, last = air.csa1(last, HOP, CHM)
        if n == wrong_channel_at:
            channel = (channel + 1) % 37
        t = anchor + n * INTERVAL * 1250
        for i, who in enumerate(("master", "slave")):
            other = "slave" if who == "master" else "master"
            lines.append(line(t + i * 230, who, channel, aa, 0x01 | nesn[who] << 2 | sn[who] << 3))
            # The other end hears it, as 4.5.9 has it: an acknowledgement moves its SN on, unless it's stuck, and a
            # new packet its NESN.
            if nesn[who] != sn[other] and not (other == "master" and n == stuck_sn_at):
                sn[other] ^= 1
            if sn[who] == nesn[other]:
                nesn[other] ^= 1
    return "\n".join(lines)


class Check(unittest.TestCase):
    def test_a_connection_as_the_specification_has_it_passes(self):
        for csa2 in (True, False):
            problems, summary = air.check(connection(csa2=csa2), "csa2" if csa2 else "csa1")
            self.assertEqual(problems, [], summary)
            self.assertIn("30 events", summary)

    def test_an_event_on_the_wrong_channel_is_found(self):
        problems, _ = air.check(connection(wrong_channel_at=12))
        self.assertTrue(any("event 12" in p for p in problems), problems)

    def test_the_wrong_algorithm_is_found(self):
        problems, _ = air.check(connection(csa2=False), "csa2")
        self.assertTrue(any("CSA #2" in p for p in problems), problems)

    def test_an_sn_that_doesnt_move_when_acknowledged_is_found(self):
        problems, _ = air.check(connection(stuck_sn_at=5))
        self.assertTrue(any("SN" in p for p in problems), problems)

    def test_channels_and_the_specifications_sample_data(self):
        self.assertEqual([air.channel_of(f) for f in (2402, 2404, 2424, 2426, 2428, 2478, 2480)], [37, 0, 10, 38, 11, 36, 39])
        # Vol 6 Part C 3.1, as kcore's own test has them, from another reading.
        self.assertEqual([air.csa2(n, 0x8E89BED6, CHM) for n in (1, 2, 3)], [20, 6, 21])
        nine = sum(1 << c for c in (9, 10, 21, 22, 23, 33, 34, 35, 36))
        self.assertEqual([air.csa2(n, 0x8E89BED6, nine) for n in (6, 7, 8)], [23, 9, 34])


if __name__ == "__main__":
    unittest.main()

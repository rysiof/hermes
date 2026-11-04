"""The simulator against what ETG.1000 and ETG.2010 say a slave does, with frames written out by hand here."""

import struct
import unittest

import ethercat_sim as sim

MASTER = bytes.fromhex("525400123456")


def frame(*datagrams):
    """An EtherCAT frame of (command, index, address, data) datagrams, as ETG.1000.4 lays them out."""
    body = b""
    for n, (command, index, address, data) in enumerate(datagrams):
        more = 0x8000 if n + 1 < len(datagrams) else 0
        body += struct.pack("<BBIHH", command, index, address, len(data) | more, 0) + data + b"\0\0"
    header = struct.pack("<H", len(body) | 0x1000)
    out = b"\xff" * 6 + MASTER + struct.pack("!H", sim.ETHERTYPE) + header + body
    return out + bytes(max(0, 60 - len(out)))


def datagrams(answer):
    """(command, address, data, wkc) of each datagram that came back."""
    out = []
    at = 16
    while True:
        command, _, address, flags, _ = struct.unpack_from("<BBIHH", answer, at)
        size = flags & 0x7FF
        data = answer[at + 10:at + 10 + size]
        out.append((command, address, data, struct.unpack_from("<H", answer, at + 10 + size)[0]))
        at += 12 + size
        if not flags & 0x8000:
            return out


def position(n):
    return (-n) & 0xFFFF


def station(n):
    return 0x1000 + n


class Line(unittest.TestCase):
    def setUp(self):
        self.line = sim.Line()

    def one(self, command, address, data):
        return datagrams(self.line.handle(frame((command, 1, address, data))))[0]

    def addressed(self):
        for n in range(3):
            self.one(sim.APWR, position(n) | sim.STATION_ADDRESS << 16, struct.pack("<H", station(n)))

    def fp(self, n, register):
        return station(n) | register << 16

    def test_a_broadcast_read_is_counted_by_every_slave(self):
        _, _, data, wkc = self.one(sim.BRD, 0, b"\0\0")
        self.assertEqual(wkc, 3)
        self.assertEqual(data[0], 0x11, "the ORed type of three ET1100s")

    def test_auto_increment_addresses_the_slave_at_that_position(self):
        self.addressed()
        for n in range(3):
            _, _, data, wkc = self.one(sim.FPRD, self.fp(n, sim.STATION_ADDRESS), b"\0\0")
            self.assertEqual((struct.unpack("<H", data)[0], wkc), (station(n), 1))
        _, address, _, _ = self.one(sim.APRD, position(1), b"\0\0")
        self.assertEqual(address & 0xFFFF, position(1) + 3 & 0xFFFF, "each slave adds one")
        self.assertEqual(self.one(sim.FPRD, self.fp(7, 0), b"\0")[3], 0, "nobody's 0x1007")

    def test_sii_reads_and_its_checksum(self):
        self.addressed()
        words = []
        for address in range(0, 0x10, 4):
            control = struct.pack("<HI", 0x0100, address)
            self.one(sim.FPWR, self.fp(2, sim.SII_CONTROL), control)
            _, _, status, _ = self.one(sim.FPRD, self.fp(2, sim.SII_CONTROL), b"\0\0")
            self.assertFalse(struct.unpack("<H", status)[0] & 0x8000, "not busy")
            _, _, data, _ = self.one(sim.FPRD, self.fp(2, sim.SII_DATA), bytes(8))
            words += struct.unpack("<4H", data)
        head = struct.pack("<8H", *words[:8])
        self.assertEqual(sim.crc8(head[:14] + head[14:15]), 0, "a CRC over itself and its own CRC is 0")
        vendor, product = struct.unpack("<II", struct.pack("<4H", *words[8:12]))
        self.assertEqual((vendor, product), (sim.VENDOR, 0x0A10))

    def configure(self, n, outputs, inputs):
        """SMs and FMMUs as a master would for slave n, at logical addresses of its own."""
        sms = []
        if outputs:
            sms.append((0x1000, outputs, sim.OUT_CONTROL))
        if inputs:
            sms.append((0x1100, inputs, sim.IN_CONTROL))
        for index, (start, length, control) in enumerate(sms):
            self.one(sim.FPWR, self.fp(n, sim.SM + 8 * index), struct.pack("<HHBBBB", start, length, control, 0, 1, 0))
        fmmu = 0
        if outputs:
            entry = struct.pack("<IHBBHBBBxxx", 0x100 * n, outputs, 0, 7, 0x1000, 0, 2, 1)
            self.one(sim.FPWR, self.fp(n, sim.FMMU), entry)
            fmmu = 1
        if inputs:
            entry = struct.pack("<IHBBHBBBxxx", 0x100 * n + 0x80, inputs, 0, 7, 0x1100, 0, 1, 1)
            self.one(sim.FPWR, self.fp(n, sim.FMMU + 16 * fmmu), entry)

    def state(self, n):
        _, _, data, _ = self.one(sim.FPRD, self.fp(n, sim.AL_STATUS), bytes(6))
        status, _, code = struct.unpack("<HHH", data)
        return status, code

    def request(self, n, state):
        self.one(sim.FPWR, self.fp(n, sim.AL_CONTROL), struct.pack("<H", state))

    def test_the_state_machine_holds_to_its_configuration(self):
        self.addressed()
        self.request(2, sim.SAFEOP)
        self.assertEqual(self.state(2), (sim.INIT | sim.ERROR, sim.INVALID_STATE_CHANGE), "INIT to SAFEOP")
        self.request(2, sim.PREOP)
        self.assertEqual(self.state(2), (sim.INIT | sim.ERROR, sim.INVALID_STATE_CHANGE), "until acknowledged")
        self.request(2, sim.PREOP | sim.ERROR)
        self.assertEqual(self.state(2), (sim.PREOP, 0))
        self.request(2, sim.SAFEOP)
        self.assertEqual(self.state(2), (sim.PREOP | sim.ERROR, sim.INVALID_OUTPUTS), "no SMs")
        self.configure(2, 2, 4)
        self.request(2, sim.SAFEOP | sim.ERROR)
        self.assertEqual(self.state(2), (sim.SAFEOP, 0))
        self.request(2, sim.OP)
        self.assertEqual(self.state(2), (sim.SAFEOP | sim.ERROR, sim.SM_WATCHDOG), "no outputs yet")
        _, _, data, wkc = self.one(sim.LRW, 0x200, struct.pack("<H", 0x1234) + bytes(0x80 + 4 - 2))
        self.assertEqual(wkc, 3, "read and written")
        self.request(2, sim.OP | sim.ERROR)
        self.assertEqual(self.state(2), (sim.OP, 0))
        _, _, data, _ = self.one(sim.LRD, 0x280, bytes(4))
        self.assertEqual(struct.unpack("<HH", data), (0x1234 ^ 0xFFFF, 1))

    def test_inputs_without_their_fmmu_are_refused(self):
        self.addressed()
        self.request(1, sim.PREOP)
        self.one(sim.FPWR, self.fp(1, sim.SM), struct.pack("<HHBBBB", 0x1100, 1, sim.IN_CONTROL, 0, 1, 0))
        self.request(1, sim.SAFEOP)
        self.assertEqual(self.state(1), (sim.PREOP | sim.ERROR, sim.INVALID_INPUTS))

    def test_the_line_breaks_at_its_two_hundredth_process_frame(self):
        self.addressed()
        for n, (outputs, inputs) in enumerate(((1, 0), (0, 1), (2, 4))):
            self.configure(n, outputs, inputs)
        image = bytes(0x300)
        counts = [datagrams(self.line.handle(frame((sim.LRW, 1, 0, image))))[0][3] for _ in range(sim.BREAK_AT + sim.BREAK_FOR + 1)]
        self.assertEqual(counts[0], 2 + 1 + 3)
        self.assertEqual(counts[sim.BREAK_AT - 2], 6)
        self.assertEqual(set(counts[sim.BREAK_AT - 1:sim.BREAK_AT + sim.BREAK_FOR - 1]), {3}, "without the analogue one")
        self.assertEqual(counts[-1], 6)

    def test_distributed_clocks_are_put_in_step_by_the_specifications_arithmetic(self):
        self.addressed()
        self.one(sim.BWR, sim.DC_RECEIVE << 16, bytes(4))
        times = []
        for n in range(3):
            _, _, ports, _ = self.one(sim.FPRD, self.fp(n, sim.DC_RECEIVE), bytes(8))
            _, _, ecat, _ = self.one(sim.FPRD, self.fp(n, sim.DC_RECEIVE_ECAT), bytes(8))
            times.append((struct.unpack("<II", ports), struct.unpack("<Q", ecat)[0]))
        loop = [(p1 - p0) & 0xFFFFFFFF for (p0, p1), _ in times]
        self.assertEqual(loop, [4 * sim.DELAY_NS, 2 * sim.DELAY_NS, 0])
        for n in range(1, 3):
            delay = (loop[0] - loop[n]) // 2
            offset = (times[0][1] - times[n][1] + delay) & (1 << 64) - 1
            self.one(sim.FPWR, self.fp(n, sim.DC_OFFSET), struct.pack("<Q", offset))
            self.one(sim.FPWR, self.fp(n, sim.DC_DELAY), struct.pack("<I", delay))
        self.one(sim.FRMW, self.fp(0, sim.DC_SYSTEM_TIME), bytes(8))
        for n in range(1, 3):
            _, _, difference, _ = self.one(sim.FPRD, self.fp(n, sim.DC_DIFFERENCE), bytes(4))
            self.assertEqual(struct.unpack("<I", difference)[0] & 0x7FFFFFFF, 0)

    def test_what_isnt_ethercat_goes_unanswered(self):
        self.assertIsNone(self.line.handle(b"\xff" * 12 + b"\x08\x00" + bytes(46)))
        bad = bytearray(frame((sim.BRD, 1, 0, b"\0\0")))
        bad[15] = 0x50
        self.assertIsNone(self.line.handle(bytes(bad)), "not of type 1")

    def test_several_datagrams_in_a_frame_each_get_their_own_count(self):
        answer = self.line.handle(frame((sim.BRD, 1, 0, b"\0\0"), (sim.APRD, 2, position(2), b"\0\0")))
        self.assertEqual([wkc for *_, wkc in datagrams(answer)], [3, 1])
        self.assertTrue(answer[6] & 0x02, "the source address marked on its way back")


if __name__ == "__main__":
    unittest.main()

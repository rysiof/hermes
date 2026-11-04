"""A line of EtherCAT slaves, simulated from ETG.1000, as the far end of an image's EtherCAT master.

This is this repository's own simulator, written from the specification: ETG.1000.3 and .4 for frames,
datagrams, addressing, working counters and the ESC's registers, ETG.1000.6 for the state machine, ETG.2010
for the SII EEPROM, and the ESC datasheets' description of distributed clocks. No real slave, and no
third-party implementation, is on the other end. What it can show is that the master does what the
specification says to a slave that does what the specification says, as this reads it.

The line, in order from the master:
  0. HRM-DO8: eight digital outputs, 1 byte, by SM0.
  1. HRM-DI8: eight digital inputs, 1 byte, by SM0, wired to DO8's outputs: what they are as the frame gets there.
  2. HRM-AIO: an analogue setpoint of 2 bytes out by SM0, and 4 bytes in by SM1: the setpoint inverted, and
     how many frames have written a setpoint, both 16 bits.
Each has a 64-bit clock of its own, at an offset of its own, and the frame takes DELAY_NS to go a hop.

At the 200th frame carrying process data, the line breaks after slave 1 for 20 frames, as if a cable had
come out, so that the master has to see it by its working counters.

Run as a peer: `ethercat_sim.py --fd N`, with N a listening socket QEMU's `-netdev socket,connect=` reaches.
Each frame is a 32-bit big-endian length and that many bytes. It ends when QEMU goes away, and fails, saying
why, if the master never got the line to OP, or if its clocks aren't in step once it said they were.
"""

import argparse
import socket
import struct
import sys
import time

ETHERTYPE = 0x88A4
DELAY_NS = 500
BREAK_AT = 200
BREAK_FOR = 20

# Commands, ETG.1000.4 table 13.
NOP, APRD, APWR, APRW, FPRD, FPWR, FPRW, BRD, BWR, BRW, LRD, LWR, LRW, ARMW, FRMW = range(15)
READS = {APRD, FPRD, BRD, LRD, ARMW, FRMW}
WRITES = {APWR, FPWR, BWR, LWR}
READ_WRITES = {APRW, FPRW, BRW, LRW}

# Registers.
STATION_ADDRESS = 0x0010
DL_STATUS = 0x0110
AL_CONTROL = 0x0120
AL_STATUS = 0x0130
AL_STATUS_CODE = 0x0134
SII_CONTROL = 0x0502
SII_ADDRESS = 0x0504
SII_DATA = 0x0508
FMMU = 0x0600
SM = 0x0800
DC_RECEIVE = 0x0900
DC_SYSTEM_TIME = 0x0910
DC_RECEIVE_ECAT = 0x0918
DC_OFFSET = 0x0920
DC_DELAY = 0x0928
DC_DIFFERENCE = 0x092C

INIT, PREOP, BOOT, SAFEOP, OP = 1, 2, 3, 4, 8
ERROR = 0x10
# AL status codes, ETG.1000.6 table 11.
INVALID_STATE_CHANGE = 0x0011
SM_WATCHDOG = 0x001B
INVALID_OUTPUTS = 0x001D
INVALID_INPUTS = 0x001E

# SII categories, ETG.2010.
CAT_STRINGS, CAT_GENERAL, CAT_FMMU, CAT_SYNCM, CAT_TXPDO, CAT_RXPDO, CAT_END = 10, 30, 40, 41, 50, 51, 0xFFFF
VENDOR = 0x48524D53


def crc8(data):
    """ETG.2010's checksum of the SII's first 14 bytes: x^8 + x^2 + x + 1, from 0xFF."""
    crc = 0xFF
    for byte in data:
        crc ^= byte
        for _ in range(8):
            crc = (crc << 1 ^ 0x07) & 0xFF if crc & 0x80 else crc << 1 & 0xFF
    return crc


def make_sii(name, product, syncms, fmmus, txpdo_bits, rxpdo_bits):
    """An SII image, as words: the configuration area with its checksum, the identity, and categories."""
    words = [0] * 0x40
    words[0] = 0x0005  # PDI control: none, as there's no PDI here
    head = struct.pack("<7H", *words[:7])
    words[7] = crc8(head)
    words[0x08:0x10] = struct.unpack("<8H", struct.pack("<4I", VENDOR, product, 0x00010000, 0x1000 + product))
    words[0x3E] = 1  # 2 KiB, as size + 1 KiB
    words[0x3F] = 1

    def category(kind, payload):
        if len(payload) % 2:
            payload += b"\0"
        return list(struct.unpack(f"<{2 + len(payload) // 2}H", struct.pack("<HH", kind, len(payload) // 2) + payload))

    strings = bytes([1, len(name)]) + name.encode()
    general = bytes([0, 0, 0, 1]) + bytes(28)
    syncm = b"".join(struct.pack("<HHBBBB", start, length, control, 0, 1, kind) for start, length, control, kind in syncms)
    words += category(CAT_STRINGS, strings)
    words += category(CAT_GENERAL, general)
    words += category(CAT_FMMU, bytes(fmmus))
    words += category(CAT_SYNCM, syncm)
    for kind, bits, sm in ((CAT_RXPDO, rxpdo_bits, 0), (CAT_TXPDO, txpdo_bits, len(syncms) - 1)):
        if bits:
            entry = struct.pack("<HBBBBH", 0x7000 if kind == CAT_RXPDO else 0x6000, 1, 0, 0x07, bits, 0)
            words += category(kind, struct.pack("<HBBBBH", 0x1600 if kind == CAT_RXPDO else 0x1A00, 1, sm, 0, 0, 0) + entry)
    words += [CAT_END, 0]
    return words


OUT_CONTROL = 0x64
IN_CONTROL = 0x20


class Slave:
    def __init__(self, position, name, product, outputs, inputs, offset_ns):
        self.position = position
        self.name = name
        self.memory = bytearray(0x2000)
        self.outputs = outputs
        self.inputs = inputs
        syncms = []
        fmmus = []
        self.out_sm = self.in_sm = None
        if outputs:
            self.out_sm = (len(syncms), 0x1000, outputs[1])
            syncms.append((0x1000, outputs[1], OUT_CONTROL, 3))
            fmmus.append(1)
        if inputs:
            self.in_sm = (len(syncms), 0x1100, inputs[1])
            syncms.append((0x1100, inputs[1], IN_CONTROL, 4))
            fmmus.append(2)
        self.sii = make_sii(name, product, syncms, fmmus, 8 * (inputs[1] if inputs else 0), 8 * (outputs[1] if outputs else 0))
        # The ESC: an ET1100-like type, 8 FMMUs and 8 SMs, 8 KiB, and DC with 64 bits.
        self.memory[0x0000:0x0008] = bytes([0x11, 0x02, 0x00, 0x00, 8, 8, 8, 0])
        self.memory[0x0008:0x000A] = struct.pack("<H", 0x000C)
        self.set16(AL_STATUS, INIT)
        self.offset_ns = offset_ns
        self.written_since_safeop = False
        self.frames_written = 0
        self.dc_checked = False

    def get16(self, address):
        return struct.unpack_from("<H", self.memory, address)[0]

    def set16(self, address, value):
        struct.pack_into("<H", self.memory, address, value)

    def local(self, now):
        return (now + self.offset_ns) & 0xFFFF_FFFF_FFFF_FFFF

    def system_time(self, now):
        return (self.local(now) + struct.unpack_from("<Q", self.memory, DC_OFFSET)[0]) & 0xFFFF_FFFF_FFFF_FFFF

    def read(self, address, length, now):
        if address <= DC_SYSTEM_TIME < address + length:
            struct.pack_into("<Q", self.memory, DC_SYSTEM_TIME, self.system_time(now))
        return bytes(self.memory[address:address + length])

    def write(self, address, data, now, simulator):
        for at, byte in enumerate(data):
            register = address + at
            # The identity, DL status and AL status are the slave's own.
            if register < 0x0010 or 0x0110 <= register < 0x0120 or 0x0130 <= register < 0x0140:
                continue
            if DC_SYSTEM_TIME <= register < DC_SYSTEM_TIME + 8 or DC_RECEIVE <= register < DC_RECEIVE + 4:
                continue
            self.memory[register] = byte
        if address <= DC_RECEIVE < address + len(data):
            simulator.latch(self, now)
        if address <= DC_SYSTEM_TIME < address + len(data) and len(data) >= 8:
            self.compare(struct.unpack_from("<Q", data, DC_SYSTEM_TIME - address)[0], now)
        if address <= AL_CONTROL < address + len(data):
            self.request_state(self.get16(AL_CONTROL))
        if address <= SII_CONTROL < address + len(data):
            self.sii_command()

    def compare(self, received, now):
        """A system time written, as an FRMW from the reference passes: what's kept is how far this one's off."""
        mine = self.system_time(now)
        delay = struct.unpack_from("<I", self.memory, DC_DELAY)[0]
        difference = (received + delay - mine) & 0xFFFF_FFFF_FFFF_FFFF
        if difference >= 1 << 63:
            difference -= 1 << 64
        magnitude = min(abs(difference), 0x7FFF_FFFF)
        struct.pack_into("<I", self.memory, DC_DIFFERENCE, magnitude | (0x8000_0000 if difference < 0 else 0))
        self.dc_checked = True
        self.dc_error = difference

    def sii_command(self):
        control = self.get16(SII_CONTROL)
        if control & 0x0100:
            address = struct.unpack_from("<I", self.memory, SII_ADDRESS)[0]
            words = [self.sii[address + n] if address + n < len(self.sii) else 0xFFFF for n in range(4)]
            self.memory[SII_DATA:SII_DATA + 8] = struct.pack("<4H", *words)
            # It's read at once here, with busy clear; 8 bytes a time.
            self.set16(SII_CONTROL, (control & ~0x0300 & ~0x8000) | 0x0040)

    def sm_ok(self, sm):
        if sm is None:
            return True
        index, start, length = sm
        base = SM + 8 * index
        got_start, got_length, control, _, activate, _ = struct.unpack_from("<HHBBBB", self.memory, base)
        wanted = OUT_CONTROL if sm is self.out_sm else IN_CONTROL
        return got_start == start and got_length == length and control & 0x0F == wanted & 0x0F and activate & 1

    def fmmu_ok(self, sm, kind):
        if sm is None:
            return True
        _, start, length = sm
        for n in range(8):
            _, flength, _, _, physical, _, fkind, active = struct.unpack_from("<IHBBHBBB", self.memory, FMMU + 16 * n)
            if active & 1 and fkind == kind and physical == start and flength == length:
                return True
        return False

    def request_state(self, control):
        status = self.get16(AL_STATUS)
        state, error = status & 0x0F, status & ERROR
        wanted = control & 0x0F
        if error and not control & ERROR:
            # In error, it waits for the master to acknowledge.
            return
        if wanted == INIT:
            return self.set_state(INIT)
        allowed = {INIT: {PREOP}, PREOP: {PREOP, SAFEOP}, SAFEOP: {PREOP, SAFEOP, OP}, OP: {PREOP, SAFEOP, OP}}
        if wanted not in allowed.get(state, set()):
            return self.set_state(state, INVALID_STATE_CHANGE)
        if wanted in (SAFEOP, OP) and state == PREOP:
            if not (self.sm_ok(self.out_sm) and self.fmmu_ok(self.out_sm, 2)):
                return self.set_state(state, INVALID_OUTPUTS)
            if not (self.sm_ok(self.in_sm) and self.fmmu_ok(self.in_sm, 1)):
                return self.set_state(state, INVALID_INPUTS)
            self.written_since_safeop = False
        if wanted == OP and self.outputs and not self.written_since_safeop:
            # ETG.1000.6: outputs have to be valid before OP, which they aren't until the master's sent some.
            return self.set_state(state, SM_WATCHDOG)
        self.set_state(wanted)

    def set_state(self, state, code=0):
        self.set16(AL_STATUS, state | (ERROR if code else 0))
        self.set16(AL_STATUS_CODE, code)

    def state(self):
        return self.get16(AL_STATUS) & 0x0F

    def fmmus(self):
        for n in range(8):
            logical, length, _, _, physical, _, kind, active = struct.unpack_from("<IHBBHBBB", self.memory, FMMU + 16 * n)
            if active & 1 and length:
                yield logical, length, physical, kind

    def process(self):
        """What the slave's application does between frames."""
        if self.name == "HRM-AIO" and self.state() in (SAFEOP, OP):
            setpoint = self.get16(0x1000)
            self.set16(0x1100, setpoint ^ 0xFFFF)
            self.set16(0x1102, self.frames_written & 0xFFFF)


class Line:
    def __init__(self):
        self.slaves = [
            Slave(0, "HRM-DO8", 0x0D08, (0x1000, 1), None, 1_000_000_123),
            Slave(1, "HRM-DI8", 0x0108, None, (0x1100, 1), 7_777_777_777),
            Slave(2, "HRM-AIO", 0x0A10, (0x1000, 2), (0x1100, 4), 42_000_000_000),
        ]
        self.process_frames = 0
        self.broken_from = None
        self.reached_op = False
        self.frames = 0

    def latch(self, slave, arrive):
        """A write to 0x0900: each port's receive time, in local time. Port 0 as the frame reaches the slave, and
        port 1 as it comes back from the rest of the line, which the last one closes."""
        last = len(self.slaves) - 1
        back = arrive + 2 * (last - slave.position) * DELAY_NS
        port1 = back if slave.position < last else arrive
        struct.pack_into("<II", slave.memory, DC_RECEIVE, slave.local(arrive) & 0xFFFF_FFFF, slave.local(port1) & 0xFFFF_FFFF)
        struct.pack_into("<Q", slave.memory, DC_RECEIVE_ECAT, slave.local(arrive))

    def reachable(self):
        if self.broken_from is not None and self.process_frames < BREAK_AT + BREAK_FOR:
            return self.slaves[:self.broken_from]
        return self.slaves

    def handle(self, frame):
        """A frame from the master, processed by each slave in turn, and what comes back; None if it isn't
        EtherCAT, which a slave passes on untouched to nobody."""
        if len(frame) < 16 or struct.unpack_from("!H", frame, 12)[0] != ETHERTYPE:
            return None
        header = struct.unpack_from("<H", frame, 14)[0]
        if header >> 12 != 1:
            return None
        frame = bytearray(frame)
        length = header & 0x7FF
        end = 16 + length
        datagrams = []
        at = 16
        while at + 12 <= end:
            command, index, address, flags, _irq = struct.unpack_from("<BBIHH", frame, at)
            size = flags & 0x7FF
            datagrams.append((at, command, address, size))
            at += 10 + size + 2
            if not flags & 0x8000:
                break
        carries_process_data = any(command in (LRD, LWR, LRW) for _, command, _, _ in datagrams)
        if carries_process_data:
            self.process_frames += 1
            if self.process_frames == BREAK_AT:
                self.broken_from = 2
        now = time.monotonic_ns()
        for slave in self.reachable():
            when = now + slave.position * DELAY_NS
            for at, command, address, size in datagrams:
                self.datagram(slave, frame, at, command, address, size, when)
            slave.process()
        # The first slave sets the second bit of the source address, as it goes back to the master.
        frame[6] |= 0x02
        self.frames += 1
        if all(slave.state() == OP for slave in self.slaves):
            self.reached_op = True
        return bytes(frame)

    def datagram(self, slave, frame, at, command, address, size, now):
        data = at + 10
        wkc_at = data + size
        # As this slave finds it: an auto-increment address has been added to by those before.
        address = struct.unpack_from("<I", frame, at + 2)[0]
        adp, ado = address & 0xFFFF, address >> 16
        wkc = 0
        if command in (APRD, APWR, APRW, ARMW, FPRD, FPWR, FPRW, FRMW):
            if command in (APRD, APWR, APRW, ARMW):
                addressed = adp == 0
                struct.pack_into("<H", frame, at + 2, (adp + 1) & 0xFFFF)
            else:
                addressed = adp == struct.unpack_from("<H", slave.memory, STATION_ADDRESS)[0]
            if command in (ARMW, FRMW):
                # The addressed one reads, every other one writes what it read.
                if addressed:
                    frame[data:wkc_at] = slave.read(ado, size, now)
                else:
                    slave.write(ado, bytes(frame[data:wkc_at]), now, self)
                wkc = 1
            elif addressed:
                wkc = self.access(slave, frame, data, wkc_at, ado, command, now)
        elif command in (BRD, BWR, BRW):
            if command in (BRD, BRW):
                current = slave.read(ado, size, now)
                frame[data:wkc_at] = bytes(a | b for a, b in zip(frame[data:wkc_at], current))
                wkc += 1
            if command in (BWR, BRW):
                slave.write(ado, bytes(frame[data:wkc_at]), now, self)
                wkc += 2 if command == BRW else 1
        elif command in (LRD, LWR, LRW):
            wkc = self.logical(slave, frame, data, address, size, command, now)
        if wkc:
            struct.pack_into("<H", frame, wkc_at, struct.unpack_from("<H", frame, wkc_at)[0] + wkc)

    def access(self, slave, frame, data, wkc_at, ado, command, now):
        if command in (APRD, FPRD):
            frame[data:wkc_at] = slave.read(ado, wkc_at - data, now)
            return 1
        if command in (APWR, FPWR):
            slave.write(ado, bytes(frame[data:wkc_at]), now, self)
            return 1
        current = slave.read(ado, wkc_at - data, now)
        slave.write(ado, bytes(frame[data:wkc_at]), now, self)
        frame[data:wkc_at] = current
        return 3

    def logical(self, slave, frame, data, address, size, command, now):
        read = written = False
        for logical, length, physical, kind in slave.fmmus():
            lo, hi = max(logical, address), min(logical + length, address + size)
            if lo >= hi:
                continue
            here = slice(data + lo - address, data + hi - address)
            there = slice(physical + lo - logical, physical + hi - logical)
            if kind == 1 and command in (LRD, LRW):
                frame[here] = slave.memory[there]
                read = True
            elif kind == 2 and command in (LWR, LRW):
                slave.memory[there] = frame[here]
                written = True
        if written:
            slave.written_since_safeop = True
            slave.frames_written += 1
            if slave.name == "HRM-DO8":
                # DI8's inputs are wired to these outputs, which the frame reaches next.
                self.slaves[1].memory[0x1100] = slave.memory[0x1000]
        if command == LRW:
            return (1 if read else 0) + (2 if written else 0)
        return 1 if read or written else 0


def serve(connection, line):
    pending = b""
    while True:
        chunk = connection.recv(65536)
        if not chunk:
            return
        pending += chunk
        while len(pending) >= 4:
            size = struct.unpack("!I", pending[:4])[0]
            if len(pending) < 4 + size:
                break
            frame, pending = pending[4:4 + size], pending[4 + size:]
            answer = line.handle(frame)
            if answer is not None:
                connection.sendall(struct.pack("!I", len(answer)) + answer)


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--fd", type=int, required=True)
    args = parser.parse_args()
    listener = socket.socket(fileno=args.fd)
    listener.settimeout(120)
    connection, _ = listener.accept()
    line = Line()
    try:
        serve(connection, line)
    except ConnectionError:
        pass
    print(f"{line.frames} frames, {line.process_frames} with process data", flush=True)
    for slave in line.slaves:
        state = {INIT: "INIT", PREOP: "PREOP", SAFEOP: "SAFEOP", OP: "OP"}.get(slave.state(), hex(slave.state()))
        clock = f", clock {slave.dc_error:+d} ns from the reference's" if slave.dc_checked else ""
        print(f"slave {slave.position} {slave.name}: {state}{clock}", flush=True)
    if not line.reached_op:
        print("FAIL: the master never had the line in OP", flush=True)
        return 1
    off = [slave for slave in line.slaves if slave.dc_checked and abs(slave.dc_error) > 100]
    if off:
        print(f"FAIL: slave {off[0].position}'s clock is {off[0].dc_error} ns out", flush=True)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())

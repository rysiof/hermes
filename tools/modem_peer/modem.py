"""A cellular modem, simulated for these tests and written from 3GPP's specifications rather than from
Hermes' code: V.250's command lines and result codes, 27.007's identity, functionality, registration,
PDP context and signal commands, and 27.010's multiplexer in its basic option, as the responder, with a
dial-up data call on a channel handed to a PPP peer. It's our own simulator, not any real modem's firmware.

It keeps a record of what was asked of it, for a test's peer script to judge.
"""

import struct
import threading
import time

FLAG = 0xF9
SABM, UA, DM, DISC, UIH, UI = 0x2F, 0x63, 0x0F, 0x43, 0xEF, 0x03
PF = 0x10
MSC, CLD, TEST, PN = 0xE1, 0xC1, 0x21, 0x81


def _crc_table():
    table = []
    for byte in range(256):
        value = byte
        for _ in range(8):
            value = (value >> 1) ^ 0xE0 if value & 1 else value >> 1
        table.append(value)
    return table


CRC = _crc_table()


def fcs(data):
    """27.010 §5.2.1.6: the reflected CRC-8 of x^8 + x^2 + x + 1, from 0xFF, and its ones' complement."""
    crc = 0xFF
    for byte in data:
        crc = CRC[crc ^ byte]
    return 0xFF - crc


def frame(dlci, command, control, info=b"", corrupt=False):
    """A frame as the modem, the responder, sends it: C/R is 1 for its responses and 0 for its commands."""
    address = (dlci << 2) | (0 if command else 2) | 1
    if len(info) > 127:
        length = struct.pack("<BB", (len(info) << 1) & 0xFE, len(info) >> 7)
    else:
        length = bytes([(len(info) << 1) | 1])
    header = bytes([address, control]) + length
    checked = header if control & ~PF == UIH else header + info
    value = fcs(checked) ^ (0x55 if corrupt else 0)
    return bytes([FLAG]) + header + info + bytes([value, FLAG])


class Decoder:
    """Frames from the TE. A frame whose FCS is wrong is dropped and counted."""

    def __init__(self):
        self.buffer = bytearray()
        self.bad_fcs = 0

    def feed(self, data):
        self.buffer += data
        frames = []
        while True:
            start = self.buffer.find(bytes([FLAG]))
            if start < 0:
                self.buffer.clear()
                return frames
            del self.buffer[:start]
            while len(self.buffer) > 1 and self.buffer[1] == FLAG:
                del self.buffer[0]
            if len(self.buffer) < 4:
                return frames
            address, control, first = self.buffer[1], self.buffer[2], self.buffer[3]
            if first & 1:
                length, at = first >> 1, 4
            else:
                if len(self.buffer) < 5:
                    return frames
                length, at = (first >> 1) | (self.buffer[4] << 7), 5
            end = at + length + 2
            if len(self.buffer) < end:
                return frames
            info = bytes(self.buffer[at : at + length])
            received = self.buffer[at + length]
            if self.buffer[end - 1] != FLAG:
                del self.buffer[:1]
                continue
            header = bytes(self.buffer[1:at])
            checked = header if control & ~PF == UIH else header + info
            del self.buffer[: end - 1]
            if fcs(checked) != received:
                self.bad_fcs += 1
                continue
            frames.append((address >> 2, bool(address & 2), control & ~PF, bool(control & PF), info))


class AtChannel:
    """One V.250 command line interpreter: the modem's line before CMUX, or a channel after."""

    def __init__(self, modem, write, name):
        self.modem = modem
        self.write_raw = write
        self.name = name
        self.line = bytearray()
        self.echo = True
        self.data = None

    def reply(self, *lines):
        for line in lines:
            self.write_raw(b"\r\n" + line.encode() + b"\r\n")

    def feed(self, data):
        if self.data is not None:
            self.data(data)
            return
        for byte in data:
            if self.echo:
                self.write_raw(bytes([byte]))
            if byte == 0x0D:
                text = self.line.decode(errors="replace").strip()
                self.line.clear()
                if text:
                    self.modem.command(self, text)
                    if self.data is not None:
                        return
            elif byte == 0x0A:
                continue
            else:
                self.line.append(byte)


class ModemSim:
    """See the module's description. `make_data(write)` gives what a dialled channel's bytes go to."""

    IMEI = "490154203237518"
    IMSI = "001010123456789"

    def __init__(self, write, make_data, log=print, searching=2):
        self.write_line = write
        self.make_data = make_data
        self.log = log
        self.lock = threading.RLock()
        self.mux = False
        self.decoder = Decoder()
        self.channels = {}
        self.line = AtChannel(self, write, "line")
        self.commands = []
        self.events = []
        self.functional = False
        self.searching = searching
        self.cmee = 0
        self.context = None
        self.corrupted = False

    def event(self, text):
        self.log(f"modem: {text}")
        self.events.append(text)

    def feed(self, data):
        with self.lock:
            if not self.mux:
                self.line.feed(data)
                return
            for dlci, cr, control, pf, info in self.decoder.feed(data):
                self._frame(dlci, cr, control, pf, info)

    def _frame(self, dlci, cr, control, pf, info):
        if control == SABM:
            self.write_line(frame(dlci, False, UA | PF))
            if dlci == 0:
                self.event("multiplexer open")
                return
            self.event(f"channel {dlci} open")
            self.channels[dlci] = AtChannel(self, lambda data, d=dlci: self._send(d, data), f"channel {dlci}")
            # The modem's own modem status for the channel, as modems send: DV, RTC and RTR.
            self.write_line(frame(0, True, UIH, bytes([MSC | 2, 2 << 1 | 1, dlci << 2 | 3, 0x8D])))
            if dlci == 1 and not self.corrupted:
                # One frame with its FCS wrong, which the TE must drop.
                self.corrupted = True
                self.write_line(frame(1, True, UIH, b"\r\nCORRUPTED\r\n", corrupt=True))
        elif control == DISC:
            self.write_line(frame(dlci, False, UA | PF))
            if dlci == 0:
                self.event("multiplexer closed")
                self.mux = False
                self.channels.clear()
            else:
                self.event(f"channel {dlci} closed")
                self.channels.pop(dlci, None)
        elif control in (UIH, UI) and dlci == 0:
            self._control(info)
        elif control in (UIH, UI):
            channel = self.channels.get(dlci)
            if channel is None:
                self.write_line(frame(dlci, False, DM | PF))
            else:
                channel.feed(info)

    def _control(self, info):
        if len(info) < 2:
            return
        kind, length = info[0], info[1] >> 1
        value = info[2 : 2 + length]
        command = bool(kind & 2)
        if kind & ~2 == MSC:
            if command:
                self.event(f"modem status from the TE for channel {value[0] >> 2}")
                self.write_line(frame(0, True, UIH, bytes([MSC, info[1]]) + value))
            else:
                self.event("modem status answered")
        elif kind & ~2 == CLD and command:
            self.event("close down")
            self.write_line(frame(0, True, UIH, bytes([CLD, 1])))
        elif command:
            self.event(f"control message {kind:#x} not supported")
            self.write_line(frame(0, True, UIH, bytes([0x11, 3, kind])))

    def _send(self, dlci, data):
        for at in range(0, len(data), 127):
            self.write_line(frame(dlci, True, UIH, data[at : at + 127]))

    def command(self, channel, text):
        self.commands.append(text)
        upper = text.upper()
        if not upper.startswith("AT"):
            channel.reply("ERROR")
            return
        body = upper[2:]
        ok = lambda *lines: channel.reply(*lines, "OK")  # noqa: E731
        if body == "":
            ok()
        elif body in ("E0", "E1"):
            channel.echo = body == "E1"
            ok()
        elif body.startswith("+CMEE="):
            self.cmee = int(body[6:] or 0)
            ok()
        elif body == "+CGMI":
            ok("Hermes Modem Simulator")
        elif body == "+CGMM":
            ok("HMS-1")
        elif body == "+CGSN":
            ok(self.IMEI)
        elif body == "+CIMI":
            ok(self.IMSI) if self.functional else self.error(channel, 10)
        elif body == "+CFUN=1":
            self.functional = True
            self.registered_after = time.monotonic() + 0.5
            self.event("radio on")
            ok()
        elif body == "+CFUN?":
            ok(f"+CFUN: {int(self.functional)}")
        elif body.startswith("+CGDCONT="):
            fields = text[len("AT+CGDCONT=") :].split(",")
            if len(fields) < 3 or fields[1] != '"IP"':
                self.error(channel, 50)
                return
            self.context = fields[2].strip('"')
            self.event(f"PDP context 1, APN {self.context}")
            ok()
        elif body in ("+CEREG?", "+CREG?"):
            status = self._registration()
            ok(f"{body[:-1]}: 0,{status}")
        elif body == "+CSQ":
            ok("+CSQ: 20,99")
        elif body == "+CMUX=0" and channel is self.line:
            ok()
            self.event("into CMUX")
            self.mux = True
        elif body.startswith("D*99") and body.endswith("#"):
            if self._registration() not in (1, 5) or self.context is None:
                channel.reply("NO CARRIER")
                return
            self.event(f"dialled on {channel.name}")
            channel.reply("CONNECT 150000000")
            channel.data = self.make_data(channel.write_raw)
        else:
            self.error(channel, 4)

    def error(self, channel, code):
        channel.reply(f"+CME ERROR: {code}" if self.cmee else "ERROR")

    def _registration(self):
        """Searching for a while after the radio's on, then home."""
        if not self.functional:
            return 0
        if self.searching > 0 or time.monotonic() < self.registered_after:
            self.searching -= 1
            return 2
        return 1

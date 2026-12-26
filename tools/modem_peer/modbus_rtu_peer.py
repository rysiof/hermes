"""pymodbus at the far end of a serial line, on a pseudo-terminal whose other side is QEMU's socket: its client for
`tests/modbus:rtu_server`, by `--pymodbus=client`, and its server for `tests/modbus:rtu_client`, by
`--pymodbus=server`. See docs/DESIGN.md §7.82.
"""

import asyncio
import logging
import os
import pty
import threading
import time
import tty
import warnings

import line
from pymodbus import FramerType
from pymodbus.client import AsyncModbusSerialClient
from pymodbus.datastore import ModbusDeviceContext, ModbusSequentialDataBlock, ModbusServerContext
from pymodbus.exceptions import ModbusIOException
from pymodbus.server import ModbusSerialServer

UNIT = 17
BAUD = 300
COILS = [address % 3 == 0 for address in range(2000)]


def check(condition, what):
    if not condition:
        raise AssertionError(what)
    line.say(f"ok: {what}")


class Terminal:
    """A pseudo-terminal with what's written to it going to the line, and the other way round."""

    def __init__(self, wire):
        self.ours, theirs = pty.openpty()
        tty.setraw(theirs)
        self.path = os.ttyname(theirs)
        # Held open, so that this side doesn't end when pymodbus isn't there.
        self.theirs = theirs
        # How much has come from the image: pymodbus passes over an answer it didn't ask for, saying nothing of it.
        self.heard = 0
        wire.feed = self._feed
        threading.Thread(target=self._read, args=[wire], daemon=True).start()

    def _feed(self, data):
        self.heard += len(data)
        os.write(self.ours, data)

    def _read(self, wire):
        while data := os.read(self.ours, 4096):
            wire.write(data)


async def ask(terminal, wire):
    client = AsyncModbusSerialClient(terminal.path, framer=FramerType.RTU, baudrate=BAUD, timeout=10, retries=3)
    check(await client.connect(), "pymodbus has the line")
    # The image may still be starting. What it's sent before then is lost.
    for _ in range(60):
        try:
            await client.read_coils(0, count=1, device_id=UNIT)
            break
        except ModbusIOException:
            pass
    r = await client.read_coils(0, count=2000, device_id=UNIT)
    check(r.bits == COILS, "function 1: 2000 coils, as many as there can be")
    r = await client.read_discrete_inputs(1, count=13, device_id=UNIT)
    check(r.bits[:13] == [(at + 1) % 3 == 1 for at in range(13)], "function 2: 13 inputs")
    r = await client.read_holding_registers(0, count=125, device_id=UNIT)
    check(r.registers == list(range(125)), "function 3: 125 registers, as many as there can be")
    r = await client.read_input_registers(7, count=3, device_id=UNIT)
    check(r.registers == [0xFFF8, 0xFFF7, 0xFFF6], "function 4: input registers")
    check(not (await client.write_coil(1501, True, device_id=UNIT)).isError(), "function 5")
    check(not (await client.write_register(150, 0xBEEF, device_id=UNIT)).isError(), "function 6")
    bits = [at % 5 < 2 for at in range(1968)]
    check(not (await client.write_coils(0, bits, device_id=UNIT)).isError(), "function 15: 1968 coils")
    r = await client.read_coils(0, count=1968, device_id=UNIT)
    check(r.bits == bits, "and they read back")
    words = [at * 259 for at in range(123)]
    check(not (await client.write_registers(10, words, device_id=UNIT)).isError(), "function 16: 123 registers")
    r = await client.read_holding_registers(10, count=123, device_id=UNIT)
    check(r.registers == words, "and they read back")
    for what, asked, code in (
        ("function 7, which it hasn't got", client.read_exception_status(device_id=UNIT), 1),
        ("a register past the end", client.read_holding_registers(200, count=1, device_id=UNIT), 2),
        ("reading past the last address", client.read_input_registers(0xFFFF, count=2, device_id=UNIT), 3),
    ):
        r = await asked
        check(r.isError() and r.exception_code == code, f"{what}: exception {getattr(r, 'exception_code', None)}")
    # A request spoilt on the way, and bytes of nothing, are passed over, and what comes after them is answered.
    for spoilt in (bytes([UNIT, 3, 0, 0, 0, 1, 0x12, 0x34]), bytes(300), b"\x11"):
        wire.write(spoilt)
        await asyncio.sleep(0.5)
        r = await client.read_holding_registers(150, count=1, device_id=UNIT)
        check(r.registers == [0xBEEF], f"answered after {len(spoilt)} bytes of nothing good")
    client.close()

    quick = AsyncModbusSerialClient(terminal.path, framer=FramerType.RTU, baudrate=BAUD, timeout=2, retries=0)
    await quick.connect()
    before = terminal.heard
    try:
        r = await quick.read_coils(0, count=1, device_id=UNIT + 1)
        raise AssertionError(f"another unit's request was answered: {r}")
    except ModbusIOException:
        check(terminal.heard == before, "silent at a request to another unit")
    await quick.write_register(151, 0xB0A, device_id=0, no_response_expected=True)
    await asyncio.sleep(2)
    check(terminal.heard == before, "silent at a request to every unit")
    r = await quick.read_holding_registers(150, count=2, device_id=UNIT)
    check(r.registers == [0xBEEF, 0xB0A], "but did it")
    await quick.write_register(199, 0xB1E, device_id=0, no_response_expected=True)
    # Closing throws away what hasn't gone yet.
    await asyncio.sleep(1)
    quick.close()


def for_us(sending, packet):
    """pymodbus 3.16 answers for a unit there isn't, saying it failed, whatever `ignore_missing_devices` says. A unit that
    isn't there says nothing."""
    return b"" if sending and packet[0] != UNIT else packet


class Server:
    """The unit that the image asks, and what it's holding once the image has done with it."""

    def __init__(self):
        registers = list(range(0x200)) + [0] * 0x200
        device = ModbusDeviceContext(
            # Blocks start at 1 for address 0, as pymodbus 3.16 has them.
            co=ModbusSequentialDataBlock(1, list(COILS)),
            di=ModbusSequentialDataBlock(1, [address % 3 == 1 for address in range(2000)]),
            hr=ModbusSequentialDataBlock(1, registers),
            ir=ModbusSequentialDataBlock(1, [~address & 0xFFFF for address in range(2000)]),
        )
        self.units = ModbusServerContext(devices={UNIT: device}, single=False)
        self.loop = None
        self.server = None

    async def run(self, path):
        self.server = ModbusSerialServer(
            self.units,
            framer=FramerType.RTU,
            port=path,
            baudrate=BAUD,
            broadcast_enable=True,
            trace_packet=for_us,
        )
        self.loop = asyncio.get_running_loop()
        await self.server.serve_forever()

    def problems(self):
        problems = []
        for what, function, address, wanted in (
            ("coil 1501", 1, 1501, True),
            ("coil 1500", 1, 1500, False),
            ("register 150", 3, 150, 0xBEEF),
            ("register 151, by a request to every unit", 3, 151, 0xB0A),
            ("the last of 123 registers", 3, 0x200 + 122, 122 * 259),
            ("register 160, by a request for three to every unit", 3, 160, 0xACE),
            ("register 162, by the same", 3, 162, 0xC0E),
        ):
            asked = self.server.context.async_getValues(UNIT, function, address, 1)
            found = asyncio.run_coroutine_threadsafe(asked, self.loop).result(10)[0]
            if found != wanted:
                problems.append(f"{what} is {found}, not {wanted}")
        return problems


def main():
    args = line.arguments(lambda p: p.add_argument("--pymodbus", choices=["client", "server"], required=True))
    logging.disable(logging.CRITICAL)
    # pymodbus 3.16 says its datastore will change in 4.0.
    warnings.simplefilter("ignore")
    wire = line.Line(args.socket)
    terminal = Terminal(wire)
    connected = threading.Event()
    problems = []
    finished = threading.Event()
    server = Server()

    def ask_it():
        connected.wait()
        try:
            asyncio.run(ask(terminal, wire))
        except Exception as error:  # pylint: disable=broad-except
            problems.append(f"{type(error).__name__}: {error}")
        finished.set()

    def answer():
        connected.wait()
        asyncio.run(server.run(terminal.path))

    threading.Thread(target=ask_it if args.pymodbus == "client" else answer, daemon=True).start()
    wire.serve(on_connect=connected.set)
    line.ready()

    def judge():
        if args.pymodbus == "server":
            return server.problems()
        # It says goodbye just before the image ends, and its last words may still be on their way.
        deadline = time.monotonic() + 5
        while not finished.is_set() and time.monotonic() < deadline:
            time.sleep(0.1)
        return problems if finished.is_set() else problems + ["pymodbus hadn't finished asking"]

    line.run_until_told(judge)


if __name__ == "__main__":
    main()

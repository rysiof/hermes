"""pymodbus, as client of the image's PLC and then as the server its client uses.

    modbus_peer.py

The image is at 192.0.2.2 on the run's tap device, with a Modbus TCP server on 502, which pymodbus's client
reads and writes by function codes 1 to 6, 15 and 16, and asks for what it has to refuse. Then pymodbus's
server starts on 5020, with registers, coils and inputs of its own for the image's client to read, and this
waits for what the image writes there and checks it with pymodbus's own client. Exits non-zero, saying why,
if anything isn't as it should be.
"""

import asyncio
import logging
import os
import sys
import time
import warnings

from pymodbus.client import AsyncModbusTcpClient
from pymodbus.datastore import ModbusDeviceContext, ModbusSequentialDataBlock, ModbusServerContext
from pymodbus.server import ModbusTcpServer

GUEST = os.environ.get("HERMES_TAP_GUEST", "192.0.2.2")
PORT = 5020


def check(condition, what):
    if not condition:
        raise AssertionError(what)
    print(f"ok: {what}")


async def connect(host, port, patience):
    deadline = time.monotonic() + patience
    while True:
        client = AsyncModbusTcpClient(host, port=port, timeout=10, retries=0)
        if await client.connect():
            return client
        client.close()
        if time.monotonic() > deadline:
            raise ConnectionError(f"nothing at {host}:{port}")
        await asyncio.sleep(0.5)


async def the_image_as_server():
    client = await connect(GUEST, 502, 120)
    print(f"connected to the image's PLC at {GUEST}:502")
    try:
        r = await client.read_holding_registers(0, count=4)
        check(r.registers == [200, 1, 800, 0], f"holding registers {r.registers}")
        r = await client.read_input_registers(0, count=3)
        check(r.registers == [215, 1013, 42], f"input registers {r.registers}")
        r = await client.read_coils(0, count=8)
        check(r.bits[:8] == [False] * 8, f"coils {r.bits[:8]}")
        r = await client.read_discrete_inputs(0, count=4)
        check(r.bits[:4] == [True, False, True, False], f"discrete inputs {r.bits[:4]}")
        r = await client.write_register(0, 250)
        check(not r.isError(), "function 6: the setpoint to 25.0")
        r = await client.write_registers(1, [2, 750])
        check(not r.isError(), "function 16: the mode and the alarm")
        r = await client.write_coil(1, True)
        check(not r.isError(), "function 5: coil 1 on")
        r = await client.write_coils(4, [True, False, True])
        check(not r.isError(), "function 15: coils 4 to 6")
        r = await client.read_coils(0, count=8)
        check(r.bits[:8] == [False, True, False, False, True, False, True, False], f"the coils read back {r.bits[:8]}")
        r = await client.read_holding_registers(0, count=4)
        check(r.registers == [250, 2, 750, 3], f"the registers read back {r.registers}")
        for name, call, code in (
            ("a setpoint out of range", client.write_register(0, 2000), 3),
            ("a register past the end", client.read_holding_registers(100, count=1), 2),
            ("writing the count of writes", client.write_register(3, 9), 2),
            ("reading across the end", client.read_input_registers(2, count=2), 2),
            ("function 7, which it hasn't got", client.read_exception_status(), 1),
        ):
            r = await call
            check(r.isError() and r.exception_code == code, f"{name}: exception {getattr(r, 'exception_code', None)}")
    finally:
        client.close()


async def the_image_as_client():
    device = ModbusDeviceContext(
        # Blocks start at 1 for address 0, as pymodbus 3.16 has them.
        hr=ModbusSequentialDataBlock(1, [7, 70, 700] + [0] * 97),
        ir=ModbusSequentialDataBlock(1, [11, 22, 33] + [0] * 97),
        co=ModbusSequentialDataBlock(1, [True, False, True, True, False, False, False, True] + [False] * 92),
        di=ModbusSequentialDataBlock(1, [False, True, True, False] + [False] * 96),
    )
    server = ModbusTcpServer(ModbusServerContext(devices=device, single=True), address=("0.0.0.0", PORT))
    task = asyncio.create_task(server.serve_forever())
    try:
        await asyncio.sleep(0.5)
        print(f"pymodbus's server on {PORT}")
        own = await connect("127.0.0.1", PORT, 10)
        deadline = time.monotonic() + 60
        while time.monotonic() < deadline:
            await asyncio.sleep(0.5)
            ten = await own.read_holding_registers(10, count=1)
            twenty = await own.read_holding_registers(20, count=3)
            coils = await own.read_coils(0, count=8)
            if ten.registers == [4242] and twenty.registers == [111, 222, 333] and coils.bits[5]:
                break
        own.close()
        check(ten.registers == [4242], f"the image wrote register 10: {ten.registers}")
        check(twenty.registers == [111, 222, 333], f"and registers 20 to 22: {twenty.registers}")
        check(coils.bits[:8] == [True, False, True, True, False, True, False, True], f"and coil 5: {coils.bits[:8]}")
        # Long enough for the image's last read, which has to be refused.
        await asyncio.sleep(2)
    finally:
        await server.shutdown()
        task.cancel()


async def run():
    await the_image_as_server()
    await the_image_as_client()


def main():
    logging.disable(logging.WARNING)
    # pymodbus 3.16 says its datastore will change in 4.0.
    warnings.simplefilter("ignore")
    try:
        asyncio.run(run())
    except Exception as error:  # pylint: disable=broad-except
        print(f"FAIL: {type(error).__name__}: {error}")
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())

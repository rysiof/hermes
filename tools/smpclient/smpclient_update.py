"""An update of a Hermes image by smpclient, a client of MCUmgr's that shares nothing with Hermes, for tests/boot's
smpclient_udp and smpclient_uart. A command at a time, as the scenario boots the machine in between:

    smpclient_update.py (--udp PORT | --serial PATH) refusals
    smpclient_update.py ... update FILE     # uploads it, asks for a test of it, and resets
    smpclient_update.py ... confirm FILE    # it's running: confirmed, and resets
"""

import argparse
import asyncio
import sys

from smpclient import SMPClient
from smpclient.generics import success
from smpclient.mcuboot import IMAGE_TLV, ImageInfo
from smpclient.requests.file_management import FileStatus
from smpclient.requests.image_management import ImageErase, ImageStatesRead, ImageStatesWrite, ImageUploadWrite
from smpclient.requests.os_management import EchoWrite, ResetWrite
from smpclient.transport.serial import SMPSerialTransport
from smpclient.transport.udp import SMPUDPTransport

EINVAL, ENOENT, EBADSTATE, ENOTSUP = 3, 5, 6, 8


def check(condition, what):
    if not condition:
        raise AssertionError(what)
    print(f"ok: {what}", flush=True)


async def done(client, request, what):
    """The answer, which has to be what smpclient takes for one of success, with nothing in it that it doesn't know."""
    answer = await client.request(request)
    check(success(answer), f"{what}: {type(answer).__name__}")
    return answer


async def refused(client, request, rc, what):
    answer = await client.request(request)
    # smpclient has an upload's refusal be of the same type as its success, with a field for the code.
    check(getattr(answer, "rc", None) == rc, f"{what}: {rc}")


async def refusals(client):
    check((await done(client, EchoWrite(d="zażółć"), "an echo")).r == "zażółć", "and it's the same")
    await refused(client, FileStatus(name="/nothing"), ENOTSUP, "a group it hasn't got")
    await refused(client, ImageStatesWrite(hash=bytes(32)), ENOENT, "testing an image that isn't there")
    images = (await done(client, ImageStatesRead(), "the images")).images
    check(len(images) == 1 and images[0].active, f"one of them: {images}")
    await refused(client, ImageStatesWrite(hash=images[0].hash), EBADSTATE, "testing the one that's running")
    await refused(client, ImageUploadWrite(off=0, data=b"not an image", len=12), EINVAL, "an upload of no image")
    await done(client, ImageErase(), "erasing the other slot")


async def update(client, path):
    info = ImageInfo.load_file(path)
    digest = info.get_tlv(IMAGE_TLV.SHA256).value
    with open(path, "rb") as file:
        content = file.read()
    offsets = [offset async for offset in client.upload(content)]
    check(offsets[-1] == len(content), f"{len(content)} bytes in {len(offsets)} pieces")
    images = (await done(client, ImageStatesRead(), "the images")).images
    check(images[1].hash == digest, "the upload's hash is the one MCUboot's format has in it")
    check(images[1].version == str(info.header.ver).split("-")[0], f"and its version: {images[1].version}")
    images = (await done(client, ImageStatesWrite(hash=digest), "a test of it")).images
    check(images[1].pending and not images[1].permanent, "is pending")
    await done(client, ResetWrite(), "a reset")


async def confirm(client, path):
    digest = ImageInfo.load_file(path).get_tlv(IMAGE_TLV.SHA256).value
    images = (await done(client, ImageStatesRead(), "the images")).images
    check(images[0].hash == digest and images[0].active and not images[0].confirmed, "the update's running, on trial")
    await refused(client, ImageErase(), EBADSTATE, "erasing the one to go back to")
    images = (await done(client, ImageStatesWrite(hash=digest, confirm=True), "a confirm")).images
    check(images[0].confirmed, "it's confirmed")
    await done(client, ResetWrite(), "a reset")


class Udp(SMPUDPTransport):
    """To a port other than MCUmgr's own, which QEMU forwards to it."""

    def __init__(self, port):
        super().__init__()
        self.port = port

    async def connect(self, address, timeout_s, port=None):
        await super().connect(address, timeout_s, port or self.port)


async def run(args):
    transport = Udp(args.udp) if args.udp else SMPSerialTransport()
    async with SMPClient(transport, "127.0.0.1" if args.udp else args.serial, timeout_s=30) as client:
        await {"refusals": refusals, "update": update, "confirm": confirm}[args.command](client, *args.file)


def main():
    parser = argparse.ArgumentParser()
    where = parser.add_mutually_exclusive_group(required=True)
    where.add_argument("--udp", type=int)
    where.add_argument("--serial")
    parser.add_argument("command", choices=["refusals", "update", "confirm"])
    parser.add_argument("file", nargs="*")
    args = parser.parse_args()
    try:
        asyncio.run(run(args))
    except Exception as failure:  # pylint: disable=broad-except
        print(f"{type(failure).__name__}: {failure}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())

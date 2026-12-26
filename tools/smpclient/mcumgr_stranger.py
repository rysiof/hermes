"""smpclient at the far end of tests/net:mcumgr_stranger, on the run's tap device: MCUmgr's file, settings, statistics
and shell groups, each answer held to smpclient's own idea of what Zephyr's have in them, and to what Python works out
for itself. See tools/net_peer/stranger.py and docs/DESIGN.md §7.82.
"""

import asyncio
import hashlib
import os
import zlib

import stranger
from smp.error import ErrorV1, ErrorV2
from smpclient import SMPClient
from smpclient.generics import success
from smpclient.requests import file_management as files
from smpclient.requests import settings_management as settings
from smpclient.requests.image_management import ImageStatesRead
from smpclient.requests.os_management import EchoWrite
from smpclient.requests.shell_management import Execute
from smpclient.requests.statistics_management import GroupData, ListOfGroups
from smpclient.transport.udp import SMPUDPTransport
from stranger import check

GUEST = os.environ.get("HERMES_TAP_GUEST", "192.0.2.2")
UP = "/ram/UP.BIN"
# What the image looks for in the file.
CONTENT = bytes((at * 7 + at // 256) & 0xFF for at in range(20000))
EINVAL, ENOENT, EMSGSIZE, ENOTSUP = 3, 5, 7, 8


async def scenario():
    async with SMPClient(SMPUDPTransport(), GUEST, timeout_s=30) as client:

        async def ask(request, what):
            answer = await client.request(request)
            check(success(answer), f"{what}: {answer if isinstance(answer, (ErrorV1, ErrorV2)) else 'as Zephyr answers'}")
            return answer

        async def refused(request, rc, what):
            answer = await client.request(request)
            check(getattr(answer, "rc", None) == rc, f"{what}: {answer}")

        check((await ask(EchoWrite(d="hello"), "echo")).r == "hello", "it's the same")
        await refused(ImageStatesRead(), ENOTSUP, "a group that isn't in this image")

        async for _ in client.upload_file(CONTENT, UP):
            pass
        check((await ask(files.FileStatus(name=UP), "status")).len == len(CONTENT), "its length")
        check(await client.download_file(UP) == CONTENT, "what comes down is what went up")
        types = (await ask(files.SupportedFileHashChecksumTypes(), "the kinds of hash")).types
        check(set(types) == {"crc32", "sha256"}, f"both: {types}")
        sha = await ask(files.FileHashChecksum(name=UP, type="sha256"), "sha256")
        check(sha.output == hashlib.sha256(CONTENT).digest() and sha.len == len(CONTENT), "as hashlib's")
        part = await ask(files.FileHashChecksum(name=UP, type="crc32", off=100, len=5000), "crc32 of a part")
        check((part.off, part.len, part.output) == (100, 5000, zlib.crc32(CONTENT[100:5100])), "as zlib's")
        await ask(files.FileClose(), "close")
        await refused(files.FileStatus(name="/ram/NONE.BIN"), ENOENT, "a file that isn't there")
        await refused(files.FileStatus(name="/ram/../UP.BIN"), EINVAL, "a path with .. in it")

        await ask(settings.WriteSetting(name="smp/greeting", val=b"hello"), "a setting written")
        read = await ask(settings.ReadSetting(name="smp/greeting"), "and read")
        check(read.val == b"hello" and read.max_size is None, "it's the same")
        # Zephyr leaves it to whoever has the setting to cut it short or refuse.
        await refused(settings.ReadSetting(name="smp/greeting", max_size=3), EMSGSIZE, "with room for less of it")
        read = await ask(settings.ReadSetting(name="smp/greeting", max_size=5000), "with room for more than there can be")
        check((read.val, read.max_size) == (b"hello", 256), "it says how much there can be")
        await ask(settings.CommitSettings(), "commit")
        await ask(settings.SaveSettings(), "save")
        await ask(settings.LoadSettings(), "load")
        await ask(settings.DeleteSetting(name="smp/greeting"), "a setting deleted")
        await refused(settings.ReadSetting(name="smp/greeting"), ENOENT, "it's gone")

        groups = (await ask(ListOfGroups(), "the statistics there are")).stat_list
        check("kernel" in groups and "obs" in groups, f"the image's own among them: {groups}")
        obs = await ask(GroupData(name="obs"), "one group's")
        check((obs.name, obs.fields) == ("obs", {"hits": 3, "level": 42}), f"what the image counted: {obs.fields}")
        await refused(GroupData(name="nobody"), ENOENT, "a group of statistics that isn't there")

        said = await ask(Execute(argv=["stranger", "zażółć"]), "a command")
        # With the line's end that Zephyr's dummy backend, too, has: SHELL_FLAG_OLF_CRLF.
        check((said.o, said.ret) == ("said zażółć\r\n", 0), f"what it printed: {said.o!r} {said.ret}")
        failed = await ask(Execute(argv=["stranger", "fail"]), "a command that fails")
        check(failed.ret == -5, f"what it returned: {failed.ret}")


def answer(_words):
    asyncio.run(scenario())
    return "ok"


if __name__ == "__main__":
    stranger.run(lambda: stranger.converse(answer))

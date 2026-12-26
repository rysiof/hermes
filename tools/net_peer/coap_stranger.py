"""aiocoap, the server of tests/net:coap_stranger, on the run's tap device, port 5683 of both its addresses. Each of its
resources is there for something a server may do: answer with a separate response after a while, send an answer's first
block and say there's more, say that a request's too long, or have a path of more options, or longer ones, than one byte
says. See stranger.py.
"""

import asyncio
import os
import threading

# CoAP over UDP alone, of all that aiocoap would serve.
os.environ["AIOCOAP_SERVER_TRANSPORT"] = "udp6"

import aiocoap
import stranger
from aiocoap import resource
from stranger import check

# What needs two bytes to say how long it is, and is as long as a path's option can be.
LONG_PART = "p" * 255


class Resource(resource.Resource):
    """Holds something, and remembers what it was asked."""

    def __init__(self, content=b"", wait=0.0):
        super().__init__()
        self.content = content
        self.wait = wait
        self.asked = []

    async def render_get(self, _request):
        self.asked.append("GET")
        await asyncio.sleep(self.wait)
        return aiocoap.Message(payload=self.content, content_format=0)

    async def render_put(self, request):
        self.asked.append("PUT")
        self.content = bytes(request.payload)
        return aiocoap.Message(code=aiocoap.CHANGED)

    async def render_delete(self, _request):
        self.asked.append("DELETE")
        self.content = b""
        return aiocoap.Message(code=aiocoap.DELETED)


class Small(resource.Resource):
    """Has no room for what's put to it, and says so as RFC 7959 2.9.3 has it, with the block it would take."""

    async def needs_blockwise_assembly(self, _request):
        # Where aiocoap does that, the answer's Block1 is the request's, which has none.
        return False

    async def render_put(self, _request):
        answer = aiocoap.Message(code=aiocoap.REQUEST_ENTITY_TOO_LARGE)
        answer.opt.block1 = (0, False, 5)
        return answer


class Echo(resource.Resource):
    async def render_post(self, request):
        return aiocoap.Message(code=aiocoap.CHANGED, payload=bytes(reversed(request.payload)))


async def serve(resources, ready, finished):
    site = resource.Site()
    for path, held in resources.items():
        site.add_resource(path.split("/"), held)
    context = await aiocoap.Context.create_server_context(site, bind=("::", 5683))
    ready.set()
    while not finished.is_set():
        await asyncio.sleep(0.1)
    await context.shutdown()


def main():
    stranger.add_ipv6()
    resources = {
        "hello": Resource(b"hello from aiocoap"),
        "slow": Resource(b"at last", wait=5.0),
        "big": Resource(bytes(range(256)) * 12),
        "most": Resource(b"m" * 1024),
        "kept": Resource(),
        "echo": Echo(),
        "small": Small(),
        "a/b/c/d/e/f/g/h/i/j/k/l/m/n/o/p": Resource(b"deep"),
        LONG_PART: Resource(b"long"),
    }
    ready, finished = threading.Event(), threading.Event()
    server = threading.Thread(target=lambda: asyncio.run(serve(resources, ready, finished)), daemon=True)
    server.start()
    check(ready.wait(60), "aiocoap is listening")
    try:
        stranger.converse()
    finally:
        finished.set()
        server.join(20)
    check(resources["slow"].asked == ["GET"], "a request answered late was made once")
    check(resources["kept"].asked == ["PUT", "GET", "DELETE", "GET"], "each method came as itself, and once")


if __name__ == "__main__":
    stranger.run(main)

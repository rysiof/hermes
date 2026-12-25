"""The websockets package, the server of tests/net:websocket_stranger, on the run's tap device, port 8080, which pings
every half second and gives up on a client that doesn't answer in ten. By path: `/echo` sends back what comes, `/parts`
sends a message of text and one of bytes in several frames each, `/bye` closes, with a code and a reason, and `/no` isn't
to be had. See stranger.py.
"""

import asyncio
import http
import threading

import stranger
from stranger import HOST4, check
from websockets.asyncio.server import serve
from websockets.exceptions import ConnectionClosed


class Server:
    def __init__(self):
        self.closes = {}
        self.latencies = []

    async def handle(self, connection):
        path = connection.request.path
        if path == "/parts":
            await connection.send(self.parts("one ", "two ", "three"))
            await connection.send(self.parts(b"\x01" * 200, b"\x02" * 300))
        elif path == "/bye":
            await connection.close(4001, "enough")
        try:
            async for message in connection:
                await connection.send(message)
        except ConnectionClosed:
            # By any code but 1000 or 1001.
            pass
        self.latencies.append(connection.latency)
        self.closes[path] = (connection.close_code, connection.close_reason, connection.protocol.close_rcvd_then_sent)
        print(f"websockets: {path} closed: {self.closes[path]}", flush=True)

    async def parts(self, *parts):
        for part in parts:
            yield part

    def refuse(self, connection, request):
        if request.path == "/no":
            return connection.respond(http.HTTPStatus.FORBIDDEN, "no\n")
        return None

    async def run(self, ready, finished):
        async with serve(self.handle, HOST4, 8080, process_request=self.refuse, ping_interval=0.5, ping_timeout=10):
            ready.set()
            while not finished.is_set():
                await asyncio.sleep(0.1)


def main():
    server, ready, finished = Server(), threading.Event(), threading.Event()
    thread = threading.Thread(target=lambda: asyncio.run(server.run(ready, finished)), daemon=True)
    thread.start()
    check(ready.wait(60), "websockets is listening")
    try:
        stranger.converse()
    finally:
        finished.set()
        thread.join(20)
    check(server.closes.get("/echo") == (1000, "", True), "the image closed what it was done with, and was answered")
    check(server.closes.get("/parts") == (1000, "", True), "and the other")
    check(server.closes.get("/bye") == (4001, "enough", False), "and answered the close it was sent, as it was sent")
    check(any(server.latencies), "and answered pings")


if __name__ == "__main__":
    stranger.run(main)

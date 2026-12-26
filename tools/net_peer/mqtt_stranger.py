"""amqtt, the broker of tests/net:mqtt_stranger and the client `linux` at its other side, on the run's tap device: one
broker on port 1883 that takes anyone, and one on 1884 that wants a name and a password, which the image has none of.

`linux` answers what the image publishes: `image/echo` backwards on `linux/echo`, and `image/many` with ten messages,
a few hundredths of a second apart, at QoS 1. There's a message kept for `linux/kept` from before the image came. See
stranger.py.
"""

import asyncio
import logging
import threading

import stranger
from amqtt.broker import Broker
from amqtt.client import MQTTClient
from stranger import HOST4, check


def broker(port, anyone):
    anonymous = "amqtt.plugins.authentication.AnonymousAuthPlugin"
    return Broker(
        {
            "listeners": {"default": {"type": "tcp", "bind": f"{HOST4}:{port}"}},
            "plugins": {anonymous: {"allow_anonymous": anyone}},
            # The image acknowledges a message when it takes it, which a busy host can hold up.
            "qos1_puback_timeout": 60,
        }
    )


class Linux:
    def __init__(self):
        self.client = MQTTClient(client_id="linux")
        self.heard = []

    async def start(self):
        await self.client.connect(f"mqtt://{HOST4}:1883/")
        await self.client.publish("linux/kept", b"from before", qos=1, retain=True)
        await self.client.subscribe([("image/#", 2)])

    async def serve(self):
        while True:
            message = await self.client.deliver_message()
            topic, data = message.topic, bytes(message.data)
            self.heard.append((topic, data))
            print(f"linux: {topic}, {len(data)} bytes", flush=True)
            if topic == "image/echo":
                await self.client.publish("linux/echo", data[::-1], qos=1)
            elif topic == "image/twice":
                # Exactly once from here, and at least once to the image, as that's what it asked for.
                await self.client.publish("linux/echo", data, qos=2)
            elif topic == "image/many":
                for number in range(10):
                    await self.client.publish("linux/many", b"%d" % number, qos=1)
                    await asyncio.sleep(0.03)

    def had(self, topic):
        return [data for heard, data in self.heard if heard == topic]


async def serve(linux, ready, finished):
    brokers = [broker(1883, True), broker(1884, False)]
    for each in brokers:
        await each.start()
    await linux.start()
    serving = asyncio.create_task(linux.serve())
    ready.set()
    while not finished.is_set() and not serving.done():
        await asyncio.sleep(0.1)
    if serving.done():
        serving.result()
    serving.cancel()
    await linux.client.disconnect()
    for each in brokers:
        await each.shutdown()


def main():
    logging.basicConfig(level=logging.INFO, format="amqtt: %(message)s")
    linux, ready, finished = Linux(), threading.Event(), threading.Event()
    amqtt = threading.Thread(target=lambda: asyncio.run(serve(linux, ready, finished)), daemon=True)
    amqtt.start()
    check(ready.wait(60), "amqtt's brokers are listening")
    try:
        stranger.converse()
    finally:
        finished.set()
        amqtt.join(20)
    # At which QoS isn't to be had here: amqtt 0.12.2 passes a message on at the subscriber's, whatever it was sent at.
    check([len(data) for data in linux.had("image/echo")] == [8, 8, 0, 3000], "each message came once")
    check(linux.had("image/note") == [b"%d" % n for n in range(20)], "and all the notes, in order")
    check(linux.had("image/quiet") == [b"still here"], "and one after a silence longer than keep-alive allows")


if __name__ == "__main__":
    stranger.run(main)

"""Linux's AF_PACKET sockets against the image's packet sockets: run on a tap device by
tools/qemu_runner/tap_peer.py, for tests/net:packet.

    packet_peer.py

Linux's own raw packet socket sends frames of type 0x88b5 to the image, which has a raw socket for that type
echo them back whole with the addresses turned round; Linux's datagram packet socket sends 0x88b6, which the
image's datagram socket echoes to its sender's address, the header written by the image's stack; and frames of
0x88b7, which nothing of the image's but its ETH_P_ALL socket may see. Sizes up to a whole frame.

The image is driven by commands to its control port, 7001: `stats`, `done`.
"""

import os
import socket
import struct
import sys
import time

TAP = os.environ.get("HERMES_TAP", "tap0")
HOST = os.environ.get("HERMES_TAP_HOST", "192.0.2.1")
GUEST = os.environ.get("HERMES_TAP_GUEST", "192.0.2.2")
GUEST_MAC = bytes.fromhex("525400123456")
RAW, DATAGRAM, UNWANTED = 0x88B5, 0x88B6, 0x88B7


class Failed(Exception):
    pass


def check(condition, what):
    if not condition:
        raise Failed(what)
    print(f"ok: {what}", flush=True)


class Image:
    def __init__(self):
        self.socket = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
        self.socket.bind((HOST, 7000))
        self.socket.settimeout(180)
        message, _ = self.socket.recvfrom(256)
        check(message == b"hello", "the image is there, with its packet sockets")
        self.socket.settimeout(10)

    def ask(self, command):
        self.socket.sendto(command.encode(), (GUEST, 7001))
        while True:
            message, _ = self.socket.recvfrom(256)
            if message != b"hello":
                return message.decode()

    def stats(self):
        return [int(word) for word in self.ask("stats").split()[1:]]


def payload(size, seed):
    return bytes((i * 31 + seed) & 0xFF for i in range(size))


def main():
    image = None
    try:
        image = Image()
        raw = socket.socket(socket.AF_PACKET, socket.SOCK_RAW, socket.htons(RAW))
        raw.bind((TAP, RAW))
        raw.settimeout(2)
        ours = raw.getsockname()[4]
        for seed, size in enumerate((46, 100, 1000, 1500)):
            data = payload(size, seed)
            raw.send(GUEST_MAC + ours + struct.pack("!H", RAW) + data)
            while True:
                frame = raw.recv(2048)
                if frame[6:12] == GUEST_MAC:
                    break
            check(frame[:6] == ours and frame[12:14] == struct.pack("!H", RAW), f"a {size}-byte raw frame comes back turned round")
            check(frame[14 : 14 + size] == data, "with all its data")

        dgram = socket.socket(socket.AF_PACKET, socket.SOCK_DGRAM, socket.htons(DATAGRAM))
        dgram.bind((TAP, DATAGRAM))
        dgram.settimeout(2)
        for seed, size in enumerate((1, 64, 1500)):
            data = payload(size, seed + 10)
            dgram.sendto(data, (TAP, DATAGRAM, 0, 0, GUEST_MAC))
            while True:
                got, address = dgram.recvfrom(2048)
                if address[4] == GUEST_MAC:
                    break
            check(address[1] == DATAGRAM, f"a {size}-byte datagram comes back, of type {address[1]:#x}")
            check(got[:size] == data, "with all its data, after a header the image's stack wrote")

        unwanted = socket.socket(socket.AF_PACKET, socket.SOCK_RAW)
        unwanted.bind((TAP, 0))
        for seed in range(5):
            unwanted.send(GUEST_MAC + ours + struct.pack("!H", UNWANTED) + payload(60, seed))
        # So that they're in before the question is.
        time.sleep(0.5)
        raw_count, raw_wrong, datagrams, everything, unwanted_seen = image.stats()
        check(raw_count == 4 and raw_wrong == 0, f"the raw socket had its 4 frames, and nothing else: {raw_count}, {raw_wrong}")
        check(datagrams == 3, f"the datagram socket had its 3: {datagrams}")
        check(unwanted_seen == 5 and everything >= 12, f"ETH_P_ALL saw all {everything}, the 5 of 0x88b7 too")
    except (Failed, OSError) as error:
        print(f"FAIL: {error!r}", flush=True)
        return 1
    finally:
        if image:
            try:
                image.ask("done")
            except OSError:
                pass
    return 0


if __name__ == "__main__":
    sys.exit(main())

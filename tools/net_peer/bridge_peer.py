"""Two of Linux's hosts on one subnet, bridged by the image: run on a tap device by
tools/qemu_runner/tap_peer.py, for tests/net:bridge.

    bridge_peer.py

The run's namespace has tap0 and 192.0.2.1. QEMU makes tap1 for the image's second device, which goes into a
second namespace, as in forward_peer.py, with 192.0.2.3 on the same subnet, and no routes: only a bridge can
put them on one wire. They find each other by ARP, and by neighbour discovery on their link-local addresses,
ping each other and carry TCP both ways through the image, and each learns the other's own Ethernet address,
not the image's. The bridge itself, at 192.0.2.2, answers with an address of its own.

The image is driven by commands to its control port, 7001: `stats`, `done`.
"""

import socket
import subprocess
import sys

from forward_peer import HOST, TAP, Failed, Outside, check, run, tcp_through

OTHER = "192.0.2.3"
BRIDGE = "192.0.2.2"
BRIDGE_MAC = "52:54:00:12:34:58"


class Image:
    def __init__(self):
        self.socket = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
        self.socket.bind((HOST, 7000))
        self.socket.settimeout(180)
        message, _ = self.socket.recvfrom(256)
        check(message == b"hello", "the image is there, bridging")
        self.socket.settimeout(10)

    def ask(self, command):
        self.socket.sendto(command.encode(), (BRIDGE, 7001))
        while True:
            message, _ = self.socket.recvfrom(256)
            if message != b"hello":
                return message.decode()


def mac_of(interface, outside=None):
    def read():
        return subprocess.run(["ip", "-br", "link", "show", interface], capture_output=True, text=True).stdout.split()[2]

    if outside:
        with outside:
            return read()
    return read()


def neighbour(address, interface, outside=None):
    def read():
        return subprocess.run(["ip", "neigh", "show", address, "dev", interface], capture_output=True, text=True).stdout

    if outside:
        with outside:
            return read()
    return read()


def link_local(interface, outside):
    with outside:
        out = subprocess.run(["ip", "-6", "-br", "addr", "show", interface], capture_output=True, text=True).stdout
    return next(word.split("/")[0] for word in out.split() if word.startswith("fe80:"))


def main():
    outside = None
    image = None
    try:
        outside = Outside()
        with outside:
            # So that its link-local address is there at once, with no wait to see if it's anyone else's.
            run("sysctl", "-qw", "net.ipv6.conf.tap1.accept_dad=0")
        outside.ip("link", "set", "lo", "up")
        outside.ip("link", "set", "tap1", "up")
        outside.ip("addr", "add", f"{OTHER}/24", "dev", "tap1")
        image = Image()
        done = subprocess.run(["ping", "-c", "3", "-i", "0.3", "-W", "2", OTHER], capture_output=True, text=True)
        check(done.returncode == 0, f"192.0.2.1 pings {OTHER} through the bridge")
        with outside:
            done = subprocess.run(["ping", "-c", "3", "-i", "0.3", "-W", "2", HOST], capture_output=True, text=True)
        check(done.returncode == 0, f"and {OTHER} pings 192.0.2.1")
        ours, theirs = mac_of(TAP), mac_of("tap1", outside)
        check(theirs in neighbour(OTHER, TAP), f"192.0.2.1 has {OTHER} at its own address, {theirs}")
        check(ours in neighbour(HOST, "tap1", outside), f"and {OTHER} has 192.0.2.1 at {ours}")
        far = link_local("tap1", outside)
        done = subprocess.run(["ping", "-6", "-c", "3", "-i", "0.3", "-W", "2", f"{far}%{TAP}"], capture_output=True, text=True)
        check(done.returncode == 0, f"neighbour discovery's groups are flooded: {far} answers on its link-local address")
        tcp_through(outside, OTHER, socket.AF_INET, 300_000, 6400)
        done = subprocess.run(["ping", "-c", "2", "-i", "0.3", "-W", "2", BRIDGE], capture_output=True, text=True)
        check(done.returncode == 0, "the bridge's own address answers")
        check(BRIDGE_MAC in neighbour(BRIDGE, TAP), "with the bridge's own Ethernet address")
        bridged, known = (int(word) for word in image.ask("stats").split()[1:])
        check(bridged > 200 and known >= 2, f"the image bridged {bridged} frames, and knows where {known} addresses are")
    except (Failed, OSError, StopIteration) as error:
        print(f"FAIL: {error!r}", flush=True)
        return 1
    finally:
        if image:
            try:
                image.ask("done")
            except OSError:
                pass
        if outside:
            outside.close()
    return 0


if __name__ == "__main__":
    sys.exit(main())

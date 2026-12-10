"""Linux's VLANs against the image's: run on a tap device by tools/qemu_runner/tap_peer.py, for tests/net:vlan.

    vlan_peer.py

Linux's own 802.1Q interfaces for VLANs 10, 20 and 30 go on the tap device, 198.18.N.1 on each, with an MTU of
1496 as the image's drivers take frames of 1514 bytes at most, tag and all. The image has interfaces on 10
and 20, at 198.18.N.2, and 2001:db8:10::2 on 10, and echoes UDP to port 7, and IPv6's to 8. Linux's sockets on each VLAN
send to it, of every size up to the MTU, and only hear it back through their own VLAN's interface if the
image tagged its answer for that VLAN; ping does too. On VLAN 30 there's nobody, and what Linux sends there
the image has to have dropped and counted.

The image is driven by commands to its control port, 7001, untagged: `stats`, `done`.
"""

import os
import socket
import subprocess
import sys

TAP = os.environ.get("HERMES_TAP", "tap0")
HOST = os.environ.get("HERMES_TAP_HOST", "192.0.2.1")
GUEST = os.environ.get("HERMES_TAP_GUEST", "192.0.2.2")


class Failed(Exception):
    pass


def check(condition, what):
    if not condition:
        raise Failed(what)
    print(f"ok: {what}", flush=True)


def run(*command):
    done = subprocess.run(command, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True, check=False)
    if done.returncode != 0:
        raise Failed(f"{' '.join(command)}: {done.stdout.strip()}")


def set_up():
    for vid in (10, 20, 30):
        name = f"{TAP}.{vid}"
        run("ip", "link", "add", "link", TAP, "name", name, "type", "vlan", "id", str(vid))
        run("ip", "link", "set", name, "mtu", "1496", "up")
        run("ip", "addr", "add", f"198.18.{vid}.1/24", "dev", name)
    run("ip", "-6", "addr", "add", "2001:db8:10::1/64", "dev", f"{TAP}.10", "nodad")


class Image:
    def __init__(self):
        self.socket = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
        self.socket.bind((HOST, 7000))
        self.socket.settimeout(180)
        message, _ = self.socket.recvfrom(256)
        check(message == b"hello", "the image is there, with its VLANs")
        self.socket.settimeout(10)

    def ask(self, command):
        self.socket.sendto(command.encode(), (GUEST, 7001))
        while True:
            message, _ = self.socket.recvfrom(256)
            if message != b"hello":
                return message.decode()


def echoed(local, remote, family, size):
    """Sends `size` bytes from `local` to the image's echo at `remote`, and says whether they came back."""
    sock = socket.socket(family, socket.SOCK_DGRAM)
    sock.bind((local, 0))
    sock.settimeout(0.5)
    payload = bytes((i * 13 + size) & 0xFF for i in range(size))
    try:
        for _ in range(10):
            sock.sendto(payload, (remote, 8 if family == socket.AF_INET6 else 7))
            try:
                data, source = sock.recvfrom(2048)
            except TimeoutError:
                continue
            return data == payload and source[0] == remote
        return False
    finally:
        sock.close()


def main():
    image = None
    try:
        set_up()
        image = Image()
        for vid in (10, 20):
            ours, theirs = f"198.18.{vid}.1", f"198.18.{vid}.2"
            for size in (1, 100, 1000, 1468):
                check(echoed(ours, theirs, socket.AF_INET, size), f"{size} bytes echoed on VLAN {vid}")
            done = subprocess.run(["ping", "-c", "2", "-i", "0.3", "-W", "2", theirs], capture_output=True, text=True)
            check(done.returncode == 0, f"ping on VLAN {vid}")
        for size in (1, 1448):
            check(echoed("2001:db8:10::1", "2001:db8:10::2", socket.AF_INET6, size), f"{size} bytes in IPv6 on VLAN 10")
        # The image's address on one VLAN isn't on another: it's answered by nothing tagged 20 for 10's.
        run("ip", "neigh", "replace", "198.18.20.2", "lladdr", "52:54:00:12:34:56", "dev", f"{TAP}.10")
        run("ip", "route", "add", "198.18.20.2/32", "dev", f"{TAP}.10")
        check(not echoed("198.18.10.1", "198.18.20.2", socket.AF_INET, 10), "VLAN 20's address isn't heard on VLAN 10")
        run("ip", "route", "del", "198.18.20.2/32", "dev", f"{TAP}.10")
        before = int(image.ask("stats").split()[1])
        check(not echoed("198.18.30.1", "198.18.30.2", socket.AF_INET, 10), "nothing answers on VLAN 30")
        after = int(image.ask("stats").split()[1])
        check(after > before, f"and the image dropped what was tagged 30: {before} then {after}")
    except (Failed, OSError) as error:
        print(f"FAIL: {error}", flush=True)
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

"""Linux as the router on a path with a smaller MTU, for the image's path MTU discovery: run on a tap device by
tools/qemu_runner/tap_peer.py, for tests/net:pmtu.

    pmtu_peer.py

The run's namespace forwards, between tap0 (192.0.2.1, 2001:db8:1::1) and a veth pair of MTU 1280 to a second
namespace (198.51.100.1, 2001:db8:2::1). The far end's routes back say `advmss`, so its TCP offers 1460-byte
segments whatever its MTU, and what the image sends at that size has to be cut down on the way: Linux's router
won't, as TCP's are DF and IPv6 is never cut up by routers, and answers with ICMP's fragmentation needed and
ICMPv6's packet too big. The far end echoes TCP on 6000 (IPv4) and 6001 (IPv6), and says how long each datagram
to 6002 was.
"""

import os
import socket
import subprocess
import sys
import threading
import time

HOST = os.environ.get("HERMES_TAP_HOST", "192.0.2.1")
TAP = os.environ.get("HERMES_TAP", "tap0")


class Failed(Exception):
    pass


def run(*command):
    done = subprocess.run(command, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True, check=False)
    if done.returncode != 0:
        raise Failed(f"{' '.join(command)}: {done.stdout.strip()}")


class Far:
    """The second namespace, at the end of the veth pair."""

    def __init__(self):
        self.holder = subprocess.Popen(["unshare", "--net", "--", "sleep", "3600"])
        self.home = os.open("/proc/self/ns/net", os.O_RDONLY)
        ours = os.stat("/proc/self/ns/net").st_ino
        path = f"/proc/{self.holder.pid}/ns/net"
        while os.stat(path).st_ino == ours:
            time.sleep(0.01)
        self.namespace = os.open(path, os.O_RDONLY)

    def __enter__(self):
        os.setns(self.namespace, os.CLONE_NEWNET)
        return self

    def __exit__(self, *_):
        os.setns(self.home, os.CLONE_NEWNET)

    def close(self):
        self.holder.kill()
        self.holder.wait()


def set_up(far):
    run("sysctl", "-qw", "net.ipv4.ip_forward=1")
    run("sysctl", "-qw", "net.ipv6.conf.all.forwarding=1")
    run("ip", "-6", "addr", "add", "2001:db8:1::1/64", "dev", TAP, "nodad")
    run("ip", "link", "add", "va", "type", "veth", "peer", "name", "vb")
    run("ip", "link", "set", "vb", "netns", str(far.holder.pid))
    run("ip", "link", "set", "va", "mtu", "1280", "up")
    run("ip", "addr", "add", "198.51.100.2/24", "dev", "va")
    run("ip", "-6", "addr", "add", "2001:db8:2::2/64", "dev", "va", "nodad")
    with far:
        run("ip", "link", "set", "lo", "up")
        run("ip", "link", "set", "vb", "mtu", "1280", "up")
        run("ip", "addr", "add", "198.51.100.1/24", "dev", "vb")
        run("ip", "-6", "addr", "add", "2001:db8:2::1/64", "dev", "vb", "nodad")
        run("ip", "route", "add", "192.0.2.0/24", "via", "198.51.100.2", "advmss", "1460")
        run("ip", "-6", "route", "add", "2001:db8:1::/64", "via", "2001:db8:2::2", "advmss", "1440")


def echo(connection):
    with connection:
        connection.settimeout(60)
        while data := connection.recv(65536):
            connection.sendall(data)


def serve(listener):
    while True:
        try:
            connection, _ = listener.accept()
        except OSError:
            return
        threading.Thread(target=echo, args=(connection,), daemon=True).start()


def main():
    far = None
    try:
        far = Far()
        set_up(far)
        with far:
            v4 = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
            v6 = socket.socket(socket.AF_INET6, socket.SOCK_STREAM)
            lengths = socket.socket(socket.AF_INET6, socket.SOCK_DGRAM)
        v4.bind(("0.0.0.0", 6000))
        v6.bind(("::", 6001))
        lengths.bind(("::", 6002))
        for listener in (v4, v6):
            listener.listen(4)
            threading.Thread(target=serve, args=(listener,), daemon=True).start()

        def say_lengths():
            while True:
                try:
                    data, sender = lengths.recvfrom(65536)
                except OSError:
                    return
                lengths.sendto(str(len(data)).encode(), sender)

        threading.Thread(target=say_lengths, daemon=True).start()
        control = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
        control.bind((HOST, 7000))
        control.settimeout(200)
        message, image = control.recvfrom(64)
        control.sendto(b"ready", image)
        while message != b"done":
            message, image = control.recvfrom(64)
            if message == b"hello":
                control.sendto(b"ready", image)
        # The image waits for this, or QEMU could end with its last word still to be sent.
        control.sendto(b"bye", image)
        print("ok: the image got through a path of 1280 bytes", flush=True)
    except (Failed, OSError) as error:
        print(f"FAIL: {error!r}", flush=True)
        return 1
    finally:
        if far:
            far.close()
    return 0


if __name__ == "__main__":
    sys.exit(main())

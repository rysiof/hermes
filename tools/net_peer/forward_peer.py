"""Linux on both sides of the image as a router: run on a tap device by tools/qemu_runner/tap_peer.py, for
tests/net:forward.

    forward_peer.py

The run's namespace has tap0, 192.0.2.1 and 2001:db8:1::1, as the inside. QEMU makes tap1 for the image's
second interface, which this moves into a second namespace of its own, the outside, with 198.51.100.1 and
2001:db8:2::1 on it, and 203.0.113.1 and 2001:db8:9::1 behind it on its loopback. Each side routes to the
other through the image, and the image routes to what's behind the outside through it as a gateway.

Then Linux's own sockets, on both sides, carry UDP and TCP of both versions through the image, read the TTL
and hop limit that arrive, and hear the image's ICMP errors as Linux understands them on their error
queues: time exceeded, no route, and with the image's outside MTU made 1280, fragmentation needed and packet
too big, which Linux takes as the path's MTU and goes by. Then the image masquerades on the outside, the
outside's route back is taken away, and UDP, TCP and ping still work from the inside, as from the image's
address, with ports kept, and nothing the outside hasn't been asked for gets in.

The image is driven by commands to its control port, 7001: `stats`, `mtu N`, `nat on|off`, `done`. Exits
non-zero, saying why, if anything isn't so.
"""

import os
import socket
import struct
import subprocess
import sys
import threading
import time
import zlib

TAP = os.environ.get("HERMES_TAP", "tap0")
HOST = os.environ.get("HERMES_TAP_HOST", "192.0.2.1")
GUEST = os.environ.get("HERMES_TAP_GUEST", "192.0.2.2")
OUTSIDE_TAP = "tap1"
HOST6 = "2001:db8:1::1"
GUEST6 = "2001:db8:1::2"
FAR = "198.51.100.1"
FAR6 = "2001:db8:2::1"
GUEST_OUTSIDE = "198.51.100.2"
BEHIND = "203.0.113.1"
BEHIND6 = "2001:db8:9::1"
NOWHERE = "100.64.0.1"
NOWHERE6 = "2001:db8:77::1"
# Linux's, some of which Python's socket module hasn't got.
IP_TTL = 2
IP_MTU_DISCOVER = 10
IP_RECVERR = 11
IP_RECVTTL = 12
IP_MTU = 14
IP_PMTUDISC_DO = 2
IPV6_UNICAST_HOPS = 16
IPV6_MTU_DISCOVER = 23
IPV6_MTU = 24
IPV6_RECVERR = 25
IPV6_RECVHOPLIMIT = 51
IPV6_HOPLIMIT = 52
IPV6_PMTUDISC_DO = 2
SO_EE_ORIGIN_ICMP = 2
SO_EE_ORIGIN_ICMP6 = 3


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


class Outside:
    """The second namespace, which tap1 is moved into once QEMU has made it."""

    def __init__(self):
        deadline = time.monotonic() + 60
        # Not by /sys, which is the host's namespace's unless it's mounted again.
        while subprocess.run(["ip", "link", "show", OUTSIDE_TAP], capture_output=True, check=False).returncode:
            if time.monotonic() > deadline:
                raise Failed("QEMU never made tap1")
            time.sleep(0.05)
        self.holder = subprocess.Popen(["unshare", "--net", "--", "sleep", "3600"])
        self.home = os.open("/proc/self/ns/net", os.O_RDONLY)
        ours = os.stat("/proc/self/ns/net").st_ino
        path = f"/proc/{self.holder.pid}/ns/net"
        while os.stat(path).st_ino == ours:
            time.sleep(0.01)
        self.namespace = os.open(path, os.O_RDONLY)
        run("ip", "link", "set", OUTSIDE_TAP, "netns", str(self.holder.pid))

    def __enter__(self):
        os.setns(self.namespace, os.CLONE_NEWNET)
        return self

    def __exit__(self, *_):
        os.setns(self.home, os.CLONE_NEWNET)

    def ip(self, *arguments):
        with self:
            run("ip", *arguments)

    def socket(self, family, kind):
        """A socket in this namespace, which it stays in whichever thread uses it."""
        with self:
            return socket.socket(family, kind)

    def close(self):
        self.holder.kill()
        self.holder.wait()


def set_up(outside):
    for command in (
        ["-6", "addr", "add", f"{HOST6}/64", "dev", TAP, "nodad"],
        ["route", "add", "198.51.100.0/24", "via", GUEST],
        ["route", "add", "203.0.113.0/24", "via", GUEST],
        ["route", "add", "100.64.0.0/10", "via", GUEST],
        ["-6", "route", "add", "2001:db8:2::/64", "via", GUEST6],
        ["-6", "route", "add", "2001:db8:9::/48", "via", GUEST6],
        ["-6", "route", "add", "2001:db8:77::/48", "via", GUEST6],
    ):
        run("ip", *command)
    for command in (
        ["link", "set", "lo", "up"],
        ["link", "set", OUTSIDE_TAP, "up"],
        ["addr", "add", f"{FAR}/24", "dev", OUTSIDE_TAP],
        ["-6", "addr", "add", f"{FAR6}/64", "dev", OUTSIDE_TAP, "nodad"],
        ["addr", "add", f"{BEHIND}/32", "dev", "lo"],
        ["-6", "addr", "add", f"{BEHIND6}/128", "dev", "lo"],
        ["route", "add", "192.0.2.0/24", "via", GUEST_OUTSIDE],
        ["-6", "route", "add", "2001:db8:1::/64", "via", "2001:db8:2::2"],
    ):
        outside.ip(*command)


class Image:
    """The image's control port, and what it says back."""

    def __init__(self):
        self.socket = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
        self.socket.bind((HOST, 7000))
        self.socket.settimeout(180)
        message, _ = self.socket.recvfrom(256)
        check(message == b"hello", "the image is there, routing")
        self.socket.settimeout(10)

    def ask(self, command):
        self.socket.sendto(command.encode(), (GUEST, 7001))
        while True:
            message, _ = self.socket.recvfrom(256)
            if message != b"hello":
                return message.decode()

    def stats(self):
        words = self.ask("stats").split()
        return [int(word) for word in words[1:]]


def family_of(address):
    return socket.AF_INET6 if ":" in address else socket.AF_INET


def received_hops(sock, size=2048):
    """A datagram, who it's from, and the TTL or hop limit it arrived with."""
    data, ancillary, _, sender = sock.recvmsg(size, 256)
    hops = None
    for level, kind, value in ancillary:
        if (level, kind) in ((socket.IPPROTO_IP, IP_TTL), (socket.IPPROTO_IPV6, IPV6_HOPLIMIT)):
            hops = struct.unpack("=i", value[:4])[0]
    return data, sender, hops


def listener(outside, family, port, hops=True):
    sock = outside.socket(family, socket.SOCK_DGRAM) if outside else socket.socket(family, socket.SOCK_DGRAM)
    sock.bind(("::" if family == socket.AF_INET6 else "0.0.0.0", port))
    if hops:
        if family == socket.AF_INET6:
            sock.setsockopt(socket.IPPROTO_IPV6, IPV6_RECVHOPLIMIT, 1)
        else:
            sock.setsockopt(socket.IPPROTO_IP, IP_RECVTTL, 1)
    sock.settimeout(0.3)
    return sock


def through(sender, to, receiver, payload, tries=30):
    """Sends until one arrives: the first to a neighbour the image doesn't know yet is lost as it asks."""
    for _ in range(tries):
        sender.sendto(payload, to)
        try:
            while True:
                data, source, hops = received_hops(receiver)
                if data == payload:
                    return source, hops
        except TimeoutError:
            continue
    raise Failed(f"nothing got through to {to}")


def udp_both_ways(outside):
    for local, far, family in ((HOST, FAR, socket.AF_INET), (HOST6, FAR6, socket.AF_INET6)):
        far_end = listener(outside, family, 6000)
        near = listener(None, family, 0)
        source, hops = through(near, (far, 6000), far_end, b"inside to outside")
        check(source[0] == local, f"UDP from {local} arrives from it at {far}")
        check(hops == 63, f"with one less TTL or hop limit: {hops}")
        source, hops = through(far_end, (local, near.getsockname()[1]), near, b"outside to inside")
        check(source[0] == far and hops == 63, f"and back from {far}, with {hops}")
        far_end.close()
        near.close()


def behind_the_gateway(outside):
    for behind, family in ((BEHIND, socket.AF_INET), (BEHIND6, socket.AF_INET6)):
        far_end = listener(outside, family, 6100)
        near = listener(None, family, 0)
        _, hops = through(near, (behind, 6100), far_end, b"to what's behind")
        check(hops == 63, f"{behind}, behind the outside, is reached by the image's route through it")
        far_end.close()
        near.close()


def icmp_error(sock, timeout=3.0):
    """The first error on a socket's error queue, as Linux read it: origin, type, code, info and who sent it."""
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        try:
            _, ancillary, _, _ = sock.recvmsg(2048, 512, socket.MSG_ERRQUEUE | socket.MSG_DONTWAIT)
        except BlockingIOError:
            time.sleep(0.05)
            continue
        for level, kind, value in ancillary:
            if (level, kind) in ((socket.IPPROTO_IP, IP_RECVERR), (socket.IPPROTO_IPV6, IPV6_RECVERR)):
                _, origin, icmp_type, code, _, info, _ = struct.unpack_from("=IBBBBII", value)
                offender = value[16:]
                if struct.unpack_from("=H", offender)[0] == socket.AF_INET6:
                    sender = socket.inet_ntop(socket.AF_INET6, offender[8:24])
                else:
                    sender = socket.inet_ntop(socket.AF_INET, offender[4:8])
                return origin, icmp_type, code, info, sender
    raise Failed("no ICMP error came")


def erring_socket(family):
    sock = socket.socket(family, socket.SOCK_DGRAM)
    if family == socket.AF_INET6:
        sock.setsockopt(socket.IPPROTO_IPV6, IPV6_RECVERR, 1)
    else:
        sock.setsockopt(socket.IPPROTO_IP, IP_RECVERR, 1)
    return sock


def errors():
    sock = erring_socket(socket.AF_INET)
    sock.setsockopt(socket.IPPROTO_IP, IP_TTL, 1)
    sock.sendto(b"one hop", (FAR, 6000))
    got = icmp_error(sock)
    check(got == (SO_EE_ORIGIN_ICMP, 11, 0, 0, GUEST), f"a TTL of 1 is time exceeded, from {GUEST}: {got}")
    sock.close()
    sock = erring_socket(socket.AF_INET6)
    sock.setsockopt(socket.IPPROTO_IPV6, IPV6_UNICAST_HOPS, 1)
    sock.sendto(b"one hop", (FAR6, 6000))
    got = icmp_error(sock)
    check(got == (SO_EE_ORIGIN_ICMP6, 3, 0, 0, GUEST6), f"a hop limit of 1 is time exceeded, from {GUEST6}: {got}")
    sock.close()
    sock = erring_socket(socket.AF_INET)
    sock.sendto(b"lost", (NOWHERE, 6000))
    got = icmp_error(sock)
    check(got[:3] == (SO_EE_ORIGIN_ICMP, 3, 0) and got[4] == GUEST, f"nowhere is net unreachable: {got}")
    sock.close()
    sock = erring_socket(socket.AF_INET6)
    sock.sendto(b"lost", (NOWHERE6, 6000))
    got = icmp_error(sock)
    check(got[:3] == (SO_EE_ORIGIN_ICMP6, 1, 0) and got[4] == GUEST6, f"and in IPv6, no route: {got}")
    sock.close()


def echo_server(sock, results):
    """Echoes one connection, then says who it was from."""
    try:
        connection, peer = sock.accept()
        connection.settimeout(60)
        while True:
            data = connection.recv(65536)
            if not data:
                break
            connection.sendall(data)
        connection.close()
        results.append(peer[0])
    except OSError as error:
        results.append(error)


def tcp_through(outside, far, family, size, port):
    """Sends `size` bytes to an echo server on the outside, and checks they all come back. Returns who the
    server thought it was talking to."""
    server = outside.socket(family, socket.SOCK_STREAM)
    server.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
    server.bind(("::" if family == socket.AF_INET6 else "0.0.0.0", port))
    server.listen(1)
    server.settimeout(60)
    results = []
    thread = threading.Thread(target=echo_server, args=(server, results))
    thread.start()
    payload = bytes((i * 7 + i // 251) & 0xFF for i in range(size))
    client = socket.create_connection((far, port), timeout=30)
    client.settimeout(60)
    received = bytearray()

    def read():
        while len(received) < size:
            data = client.recv(65536)
            if not data:
                break
            received.extend(data)

    reader = threading.Thread(target=read)
    reader.start()
    client.sendall(payload)
    reader.join(90)
    client.close()
    thread.join(30)
    server.close()
    check(zlib.crc32(received) == zlib.crc32(payload) and len(received) == size, f"{size} bytes of TCP to {far} and back")
    return results[0] if results else None


def path_mtu(image, outside):
    check(image.ask("mtu 1280") == "mtu Ok(())", "the image's outside MTU is 1280")
    sock = erring_socket(socket.AF_INET)
    sock.setsockopt(socket.IPPROTO_IP, IP_MTU_DISCOVER, IP_PMTUDISC_DO)
    sock.connect((FAR, 6000))
    try:
        sock.send(bytes(1400))
    except OSError:
        pass
    got = icmp_error(sock)
    check(got == (SO_EE_ORIGIN_ICMP, 3, 4, 1280, GUEST), f"1400 bytes with DF is fragmentation needed, 1280: {got}")
    check(sock.getsockopt(socket.IPPROTO_IP, IP_MTU) == 1280, "Linux takes 1280 as the path's MTU")
    sock.close()
    sock = erring_socket(socket.AF_INET6)
    sock.setsockopt(socket.IPPROTO_IPV6, IPV6_MTU_DISCOVER, IPV6_PMTUDISC_DO)
    sock.connect((FAR6, 6000))
    try:
        sock.send(bytes(1400))
    except OSError:
        pass
    got = icmp_error(sock)
    check(got == (SO_EE_ORIGIN_ICMP6, 2, 0, 1280, GUEST6), f"and in IPv6, packet too big, 1280: {got}")
    check(sock.getsockopt(socket.IPPROTO_IPV6, IPV6_MTU) == 1280, "Linux takes that as the path's MTU too")
    sock.close()
    # TCP finds it for itself, from what it sends at the MSS the far end offered.
    run("ip", "route", "flush", "cache")
    run("ip", "-6", "route", "flush", "cache")
    tcp_through(outside, FAR, socket.AF_INET, 200_000, 6201)
    tcp_through(outside, FAR6, socket.AF_INET6, 200_000, 6202)
    check(image.ask("mtu 1500") == "mtu Ok(())", "the outside's MTU is 1500 again")


def nat(image, outside):
    outside.ip("route", "del", "192.0.2.0/24")
    check(image.ask("nat on") == "nat Ok(())", "the image masquerades on its outside")
    far_end = listener(outside, socket.AF_INET, 6300)
    near = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
    near.bind((HOST, 40123))
    near.setsockopt(socket.IPPROTO_IP, IP_RECVTTL, 1)
    near.settimeout(0.3)
    source, _ = through(near, (FAR, 6300), far_end, b"from inside")
    check(source == (GUEST_OUTSIDE, 40123), f"the outside sees the image's address, and the port kept: {source}")
    source, hops = through(far_end, source, near, b"the answer")
    check(source == (FAR, 6300) and hops == 63, f"and its answer reaches the inside: {source}")
    stranger = outside.socket(socket.AF_INET, socket.SOCK_DGRAM)
    stranger.bind(("0.0.0.0", 6301))
    stranger.sendto(b"uninvited", (GUEST_OUTSIDE, 40123))
    near.settimeout(1.5)
    try:
        data, _ = near.recvfrom(256)
        raise Failed(f"something nobody asked for got in: {data!r}")
    except TimeoutError:
        check(True, "from another port, nothing gets in")
    stranger.close()
    peer = tcp_through(outside, FAR, socket.AF_INET, 100_000, 6302)
    check(peer == GUEST_OUTSIDE, f"TCP through it is from the image's address: {peer}")
    done = subprocess.run(["ping", "-c", "3", "-i", "0.3", "-W", "2", FAR], capture_output=True, text=True, check=False)
    check(" 0% packet loss" in done.stdout or done.returncode == 0, f"ping through it: {done.stdout.strip().splitlines()[-2:]}")
    stats = image.stats()
    check(stats[3] >= 2, f"the image is tracking its flows: {stats[3]}")
    check(image.ask("nat off") == "nat Ok(())", "and stops")
    far_end.close()
    near.close()
    outside.ip("route", "add", "192.0.2.0/24", "via", GUEST_OUTSIDE)


def main():
    outside = None
    image = None
    try:
        outside = Outside()
        set_up(outside)
        image = Image()
        udp_both_ways(outside)
        behind_the_gateway(outside)
        errors()
        tcp_through(outside, FAR, socket.AF_INET, 300_000, 6001)
        tcp_through(outside, FAR6, socket.AF_INET6, 300_000, 6002)
        path_mtu(image, outside)
        nat(image, outside)
        forwarded, dropped, expired, _ = image.stats()
        check(forwarded > 400 and expired >= 2, f"the image forwarded {forwarded}, dropped {dropped}, {expired} expired")
    except (Failed, OSError) as error:
        print(f"FAIL: {error}", flush=True)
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

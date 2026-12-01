"""A DHCPv6 server for the image's client, on a tap device, run by tools/qemu_runner/tap_peer.py for
tests/net:dhcpv6 and dhcpv6_pd.

    dhcpv6_peer.py            # dnsmasq, the host's, as the server: an address and a DNS server
    dhcpv6_peer.py --pd       # a server here, its messages made and read by scapy, for a delegated prefix

dnsmasq runs unprivileged in the run's namespace, with a range in 2001:db8::/64, its shortest lease of two
minutes, so that T1 comes a minute in, and router advertisements, for the image to have a way back to
2001:db8::1. The image says what it got from the address it got, to 2001:db8::1 port 7000; this checks that
against what dnsmasq logged it gave, then waits for the image to say it renewed, which dnsmasq has to have
logged too. dnsmasq has no prefix delegation, so with `--pd` the server is one written here, from RFC 8415,
answering Solicit, Request and Renew with an address and a /56 by scapy's DHCPv6 layers. Exits non-zero,
saying why, if anything isn't so.
"""

import argparse
import os
import socket
import struct
import subprocess
import sys
import threading
import time

TAP = os.environ.get("HERMES_TAP", "tap0")
HOST6 = "2001:db8::1"
DNS = "2001:db8::53"
PREFIX = "2001:db8:1200::"
GUEST_MAC = bytes.fromhex("525400123456")


class Failed(Exception):
    pass


def check(condition, what):
    if not condition:
        raise Failed(what)
    print(f"ok: {what}", flush=True)


def ip(*command):
    subprocess.run(["ip", *command], check=True)


class Dnsmasq:
    def __init__(self):
        self.lines = []
        self.process = subprocess.Popen(
            [
                "dnsmasq",
                # Not a daemon, which also keeps it from changing its user and group, which it can't do in a
                # namespace whose groups aren't mapped.
                "--no-daemon",
                "--conf-file=/dev/null",
                "--pid-file=",
                "--user=root",
                "--group=root",
                "--port=0",
                "--log-dhcp",
                "--log-facility=-",
                f"--interface={TAP}",
                "--bind-interfaces",
                "--dhcp-range=2001:db8::100,2001:db8::1ff,64,2m",
                f"--dhcp-option=option6:dns-server,[{DNS}]",
                "--enable-ra",
                f"--ra-param={TAP},4,600",
                "--dhcp-leasefile=/dev/null",
            ],
            stdout=subprocess.PIPE,
            stderr=subprocess.STDOUT,
            text=True,
        )
        threading.Thread(target=self.read, daemon=True).start()

    def read(self):
        for line in self.process.stdout:
            self.lines.append(line.rstrip())
            print(f"dnsmasq: {line.rstrip()}", flush=True)

    def logged(self, *words):
        return [line for line in self.lines if all(word in line for word in words)]

    def stop(self):
        self.process.terminate()
        self.process.wait(5)


class PdServer:
    """Gives every client 2001:db8::200 and 2001:db8:1200::/56, with T1 of 20 s, by scapy's layers, and sends
    router advertisements, as dnsmasq would, for the image to have a way back to 2001:db8::1."""

    def __init__(self, link_local):
        from scapy.layers import dhcp6

        self.dhcp6 = dhcp6
        self.link_local = link_local
        threading.Thread(target=self.advertise, daemon=True).start()
        self.renews = 0
        self.requests = 0
        self.socket = socket.socket(socket.AF_INET6, socket.SOCK_DGRAM)
        self.socket.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
        self.socket.bind(("::", 547))
        group = socket.inet_pton(socket.AF_INET6, "ff02::1:2") + struct.pack("@I", socket.if_nametoindex(TAP))
        self.socket.setsockopt(socket.IPPROTO_IPV6, socket.IPV6_JOIN_GROUP, group)
        self.problems = []
        threading.Thread(target=self.serve, daemon=True).start()

    def serve(self):
        d = self.dhcp6
        duid = d.DUID_LL(lladdr="02:00:00:00:00:99")
        while True:
            data, sender = self.socket.recvfrom(2048)
            # By its type, as scapy's own UDP layer does: DHCP6 alone stays the base class.
            message = d._dhcp6_dispatcher(data)
            kind = type(message)
            if kind not in (d.DHCP6_Solicit, d.DHCP6_Request, d.DHCP6_Renew, d.DHCP6_Rebind):
                continue
            client = message[d.DHCP6OptClientId]
            if bytes(client.duid)[-6:] != GUEST_MAC:
                self.problems.append(f"a client id that isn't the image's: {client.duid!r}")
                continue
            if kind in (d.DHCP6_Request, d.DHCP6_Renew) and bytes(message[d.DHCP6OptServerId].duid) != bytes(duid):
                self.problems.append(f"{kind.__name__} names another server")
                continue
            if not message.haslayer(d.DHCP6OptElapsedTime):
                self.problems.append(f"{kind.__name__} without Elapsed Time")
            answer = d.DHCP6_Advertise if kind == d.DHCP6_Solicit else d.DHCP6_Reply
            self.requests += kind == d.DHCP6_Request
            self.renews += kind == d.DHCP6_Renew
            reply = (
                answer(trid=message.trid)
                / d.DHCP6OptClientId(duid=client.duid)
                / d.DHCP6OptServerId(duid=duid)
                / d.DHCP6OptDNSServers(dnsservers=[DNS])
                / d.DHCP6OptIA_NA(
                    iaid=1, T1=20, T2=32, ianaopts=[d.DHCP6OptIAAddress(addr="2001:db8::200", preflft=40, validlft=60)]
                )
                / d.DHCP6OptIA_PD(
                    iaid=1,
                    T1=20,
                    T2=32,
                    iapdopt=[d.DHCP6OptIAPrefix(prefix=PREFIX, plen=56, preflft=40, validlft=60)],
                )
            )
            self.socket.sendto(bytes(reply), (sender[0], 546, 0, sender[3]))

    def advertise(self):
        from scapy.all import Ether, get_if_hwaddr, sendp
        from scapy.layers.inet6 import ICMPv6ND_RA, ICMPv6NDOptSrcLLAddr, IPv6

        mac = get_if_hwaddr(TAP)
        ra = (
            Ether(src=mac, dst="33:33:00:00:00:01")
            / IPv6(src=self.link_local, dst="ff02::1", hlim=255)
            / ICMPv6ND_RA(routerlifetime=600)
            / ICMPv6NDOptSrcLLAddr(lladdr=mac)
        )
        while True:
            sendp(ra, iface=TAP, verbose=False)
            time.sleep(2)

    def stop(self):
        pass


def wait_for_link_local():
    deadline = time.monotonic() + 30
    while time.monotonic() < deadline:
        with open("/proc/net/if_inet6", encoding="ascii") as f:
            for line in f:
                fields = line.split()
                if fields[5] == TAP and fields[0].startswith("fe80") and not int(fields[4], 16) & 0x40:
                    return socket.inet_ntop(socket.AF_INET6, bytes.fromhex(fields[0]))
        time.sleep(0.2)
    raise Failed("Linux never had a link-local address")


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--pd", action="store_true", help="Delegate a prefix, from a server here.")
    args = parser.parse_args()
    ip("-6", "addr", "add", f"{HOST6}/64", "dev", TAP, "nodad")
    link_local = wait_for_link_local()
    server = PdServer(link_local) if args.pd else Dnsmasq()
    control = socket.socket(socket.AF_INET6, socket.SOCK_DGRAM)
    control.bind((HOST6, 7000))
    control.settimeout(180)
    image = None
    try:
        message, image = control.recvfrom(256)
        words = message.decode().split()
        check(words[0] == "bound", f"the image has a lease: {words}")
        address = words[1]
        check(image[0] == address, f"and says so from the address it was given, {image[0]}")
        check(words[2] == DNS, f"and has the DNS server it was given, {words[2]}")
        if args.pd:
            check(address == "2001:db8::200", "the address given")
            check(words[3] == f"{PREFIX}/56", f"and the prefix delegated: {words[3]}")
            check(server.requests >= 1, "after a Request")
        else:
            low = socket.inet_pton(socket.AF_INET6, "2001:db8::100")
            high = socket.inet_pton(socket.AF_INET6, "2001:db8::1ff")
            check(low <= socket.inet_pton(socket.AF_INET6, address) <= high, "in dnsmasq's range")
            check(server.logged("DHCPREPLY", address), "which dnsmasq logs that it gave")
        control.sendto(b"ok", image)
        while True:
            message, image = control.recvfrom(256)
            if message != b"bound" and not message.startswith(b"bound "):
                break
        check(message == f"renewed {address}".encode(), f"the image renewed it: {message!r}")
        if args.pd:
            check(server.renews >= 1, "by a Renew")
        else:
            check(server.logged("DHCPRENEW", address) or server.logged("DHCPRENEW"), "which dnsmasq logs as a renewal")
        if args.pd and server.problems:
            raise Failed("; ".join(server.problems))
        control.sendto(b"done", image)
    except (Failed, OSError, IndexError) as error:
        print(f"FAIL: {error}", flush=True)
        if image:
            control.sendto(b"done", image)
        return 1
    finally:
        server.stop()
    return 0


if __name__ == "__main__":
    sys.exit(main())

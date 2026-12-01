"""python-zeroconf against the image's mDNS responder and resolver: run on a tap device by
tools/qemu_runner/tap_peer.py, for tests/net:mdns.

    mdns_peer.py

zeroconf, a stranger's mDNS and DNS-SD, finds the image's service by browsing for `_hermes._udp`, finds its
type by DNS-SD's meta-query, resolves its instance to a host, a port and TXT, and the host to its IPv4 and
IPv6 addresses, all by multicast queries the image answers. It publishes `linux-peer.local` itself, which the
image resolves by its mDNS resolver and reports to UDP port 7000, and is then told `done`. Exits non-zero,
saying why, if anything isn't so.
"""

import os
import socket
import sys
import threading
import time

from zeroconf import (
    AddressResolverIPv4,
    AddressResolverIPv6,
    IPVersion,
    ServiceBrowser,
    ServiceInfo,
    ServiceListener,
    Zeroconf,
    ZeroconfServiceTypes,
)

TAP = os.environ.get("HERMES_TAP", "tap0")
HOST = os.environ.get("HERMES_TAP_HOST", "192.0.2.1")
GUEST = os.environ.get("HERMES_TAP_GUEST", "192.0.2.2")
GUEST_LINK_LOCAL = "fe80::5054:ff:fe12:3456"
SERVICE = "_hermes._udp.local."
INSTANCE = "hermes test." + SERVICE
GUEST_HOST = "hermes-test.local."


class Failed(Exception):
    pass


def check(condition, what):
    if not condition:
        raise Failed(what)
    print(f"ok: {what}", flush=True)


class Found(ServiceListener):
    def __init__(self):
        self.names = []
        self.event = threading.Event()

    def add_service(self, zc, type_, name):
        self.names.append(name)
        self.event.set()

    def update_service(self, zc, type_, name):
        pass

    def remove_service(self, zc, type_, name):
        pass


def link_local():
    """Linux's link-local address on the tap device, once it's done with duplicate address detection."""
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
    control = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
    control.bind((HOST, 7000))
    ours = link_local()
    index = socket.if_nametoindex(TAP)
    zc = Zeroconf(interfaces=[HOST, (ours, 0, index)], ip_version=IPVersion.All)
    try:
        # Published first, so that the image can be resolving it while the rest goes on.
        peer = ServiceInfo(
            "_hermes-peer._udp.local.",
            "linux peer._hermes-peer._udp.local.",
            addresses=[socket.inet_aton(HOST)],
            port=9999,
            server="linux-peer.local.",
        )
        zc.register_service(peer)
        print("ok: linux-peer.local published", flush=True)

        found = Found()
        browser = ServiceBrowser(zc, SERVICE, found)
        check(found.event.wait(120), f"browsing finds a {SERVICE} instance")
        check(INSTANCE in found.names, f"the image's, {INSTANCE}: {found.names}")
        browser.cancel()

        types = ZeroconfServiceTypes.find(zc=zc, timeout=3)
        check(SERVICE in types, f"DNS-SD's meta-query lists {SERVICE}: {types}")

        info = zc.get_service_info(SERVICE, INSTANCE, timeout=5000)
        check(info is not None, "its instance resolves")
        check(info.server == GUEST_HOST, f"to its host, {info.server}")
        check(info.port == 4242, f"and port {info.port}")
        check(info.properties == {b"path": b"/x", b"version": b"1"}, f"with its TXT: {info.properties}")
        addresses = info.parsed_addresses()
        check(GUEST in addresses, f"and its IPv4 address: {addresses}")
        check(GUEST_LINK_LOCAL in [a.split("%")[0] for a in addresses], f"and its IPv6 address: {addresses}")

        v4 = AddressResolverIPv4(GUEST_HOST)
        check(v4.request(zc, 3000), "the host name's A record, asked for by itself")
        found = v4.parsed_addresses(IPVersion.V4Only)
        check(found == [GUEST], f"is {found}")
        v6 = AddressResolverIPv6(GUEST_HOST)
        check(v6.request(zc, 3000), "and its AAAA record")
        found = [a.split("%")[0] for a in v6.parsed_addresses(IPVersion.V6Only)]
        check(found == [GUEST_LINK_LOCAL], f"is {found}")
        nobody = AddressResolverIPv4("nobody-here.local.")
        check(not nobody.request(zc, 1500), "and a name that's nobody's goes unanswered")

        control.settimeout(120)
        message, image = control.recvfrom(256)
        check(message == f"resolved {HOST}".encode(), f"the image resolved linux-peer.local: {message!r}")
        control.sendto(b"done", image)
    except Failed as error:
        print(f"FAIL: {error}", flush=True)
        try:
            control.sendto(b"done", (GUEST, 7001))
        except OSError:
            pass
        return 1
    finally:
        zc.close()
    return 0


if __name__ == "__main__":
    sys.exit(main())

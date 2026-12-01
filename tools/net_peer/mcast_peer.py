"""Linux's stack and scapy, against the image's multicast membership: run on a tap device by
tools/qemu_runner/tap_peer.py, for tests/net:multicast.

    mcast_peer.py [--filter]

Every IGMP and MLD message the image sends is taken off the tap device by scapy and checked by scapy's own
layers: its type and records, its checksum as scapy works it out, a TTL or hop limit of 1, and the Router Alert
option. Queries are written by scapy as IGMPv3, IGMPv2, MLDv2 and MLDv1 queriers would send them, and the
answers held to what RFC 3376 and RFC 3810 want in the time allowed. Linux's own sockets send to the image's
groups, which it echoes, and to groups it isn't in, which it mustn't; and Linux joins groups the image sends
to, and checks the TTL and hop limit they come with. With `--filter`, the image's device has a multicast
filter, and a frame to a group it isn't in mustn't get as far as its stack, which it counts.

The image is driven by commands to its control port, 7001: `stats`, `join G`, `leave G`, `send G PORT`, `done`.
Exits non-zero, saying why, if anything isn't so.
"""

import argparse
import os
import socket
import struct
import subprocess
import sys
import time

from scapy.all import AsyncSniffer, Ether, IP, IPv6, get_if_hwaddr, raw, sendp
from scapy.layers.igmp import IGMP, IGMP_MQ, IGMPv3_MQ, IGMPv3_MR, IGMPv2_LG, IGMPv2_MR
from scapy.layers.inet import IPOption_Router_Alert
from scapy.layers.inet6 import (
    ICMPv6MLDMultAddrRec,
    ICMPv6MLDone,
    ICMPv6MLQuery,
    ICMPv6MLQuery2,
    ICMPv6MLReport,
    ICMPv6MLReport2,
    IPv6ExtHdrHopByHop,
    RouterAlert,
)

TAP = os.environ.get("HERMES_TAP", "tap0")
HOST = os.environ.get("HERMES_TAP_HOST", "192.0.2.1")
GUEST = os.environ.get("HERMES_TAP_GUEST", "192.0.2.2")
GUEST_MAC = "52:54:00:12:34:56"
GUEST_LINK_LOCAL = "fe80::5054:ff:fe12:3456"
GUEST_SOLICITED = "ff02::1:ff12:3456"
GROUP4 = "239.1.2.3"
GROUP6 = "ff12::4321"
# Groups the image isn't in, whose Ethernet addresses hash apart from its own groups' in all three filters.
OTHER4 = "239.9.9.9"
OTHER6 = "ff12::9999"
# Groups Linux joins, for the image to send to.
LINUX4 = "239.7.7.7"
LINUX6 = "ff12::7777"
MODE_IS_EXCLUDE = 2
CHANGE_TO_INCLUDE = 3
CHANGE_TO_EXCLUDE = 4
# Linux's, which Python's socket module hasn't got.
IP_RECVTTL = 12


class Failed(Exception):
    pass


def check(condition, what):
    if not condition:
        raise Failed(what)
    print(f"ok: {what}", flush=True)


class Image:
    """The image's control port, and what it says back."""

    def __init__(self):
        self.socket = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
        self.socket.bind((HOST, 7000))
        self.socket.settimeout(180)
        message, self.address = self.socket.recvfrom(256)
        check(message == b"hello", "the image is there")
        self.socket.settimeout(10)

    def ask(self, command):
        self.socket.sendto(command.encode(), (GUEST, 7001))
        while True:
            message, _ = self.socket.recvfrom(256)
            if message != b"hello":
                return message.decode()

    def stats(self):
        words = self.ask("stats").split()
        return int(words[1]), int(words[2])


class Wire:
    """Everything the image sends, as scapy decodes it, with when it came."""

    def __init__(self):
        self.frames = []
        self.sniffer = AsyncSniffer(iface=TAP, store=False, prn=self.take, filter=None)
        self.sniffer.start()
        time.sleep(0.5)

    def take(self, frame):
        if frame.haslayer(Ether) and frame[Ether].src == GUEST_MAC:
            self.frames.append((time.monotonic(), frame))

    def since(self, start):
        return [frame for at, frame in self.frames if at >= start]

    def stop(self):
        self.sniffer.stop()


def igmp_of(frame):
    """The IGMP message in a frame, checked as scapy sees it, or None if it's not IGMP."""
    if not frame.haslayer(IP) or frame[IP].proto != 2:
        return None
    ip = frame[IP]
    check(ip.ttl == 1, "IGMP with a TTL of 1")
    check(any(isinstance(o, IPOption_Router_Alert) for o in ip.options), "IGMP with the Router Alert option")
    # Without the padding a short frame has after it.
    message = IGMP(raw(ip)[ip.ihl * 4 : ip.len])
    again = message.copy()
    again.chksum = None
    check(IGMP(raw(again)).chksum == message.chksum, "an IGMP checksum scapy agrees with")
    check(ip.src == GUEST, f"IGMP from {GUEST}")
    return ip.dst, message


def mld_of(frame):
    """The MLD message in a frame, checked as scapy sees it, or None if it's not MLD."""
    if not frame.haslayer(IPv6) or not frame.haslayer(IPv6ExtHdrHopByHop):
        return None
    ip = frame[IPv6]
    hop = frame[IPv6ExtHdrHopByHop]
    message = hop.payload
    if not isinstance(message, (ICMPv6MLReport2, ICMPv6MLReport, ICMPv6MLDone)):
        return None
    check(ip.hlim == 1, "MLD with a hop limit of 1")
    check(any(isinstance(o, RouterAlert) and o.value == 0 for o in hop.options), "MLD with Router Alert 0")
    check(ip.src == GUEST_LINK_LOCAL, "MLD from the link-local address")
    again = IPv6(raw(ip)[: 40 + ip.plen])
    del again[type(message)].cksum
    check(IPv6(raw(again))[type(message)].cksum == message.cksum, "an MLD checksum scapy agrees with")
    return ip.dst, message


def igmp_since(wire, start):
    return [m for m in (igmp_of(f) for f in wire.since(start)) if m]


def mld_since(wire, start):
    return [m for m in (mld_of(f) for f in wire.since(start)) if m]


def records4(message):
    return [(r.rtype, r.maddr) for r in message.records]


def records6(message):
    """Each record by scapy's own layer, one at a time: scapy 2.8.0's report keeps only the first of several."""
    data = raw(message)[8:]
    found = []
    for _ in range(message.records_number):
        record = ICMPv6MLDMultAddrRec(data)
        found.append((record.rtype, record.dst))
        data = data[20 + 16 * record.sources_number + 4 * record.auxdata_len :]
    return found


def send_query(query):
    sendp(Ether(dst=multicast_mac(query), src=host_mac()) / query, iface=TAP, verbose=False)


def host_mac():
    # Not from /sys, which is still the host's own, in a namespace of the run's own.
    return get_if_hwaddr(TAP)


def multicast_mac(packet):
    if packet.haslayer(IPv6):
        tail = socket.inet_pton(socket.AF_INET6, packet[IPv6].dst)[-4:]
        return "33:33:" + ":".join(f"{b:02x}" for b in tail)
    octets = socket.inet_aton(packet[IP].dst)
    return "01:00:5e:%02x:%02x:%02x" % (octets[1] & 0x7F, octets[2], octets[3])


def ipv4_query(message, dst="224.0.0.1"):
    return IP(src=HOST, dst=dst, ttl=1, options=[IPOption_Router_Alert()]) / message


def ipv6_query(message, dst="ff02::1"):
    return IPv6(src="fe80::1", dst=dst, hlim=1) / IPv6ExtHdrHopByHop(options=[RouterAlert(value=0)]) / message


def ifindex():
    return socket.if_nametoindex(TAP)


def wait_for_link_local():
    """Until Linux has a link-local address on the tap device that's done with duplicate address detection."""
    deadline = time.monotonic() + 30
    while time.monotonic() < deadline:
        with open("/proc/net/if_inet6", encoding="ascii") as f:
            for line in f:
                fields = line.split()
                if fields[5] == TAP and fields[0].startswith("fe80") and not int(fields[4], 16) & 0x40:
                    return
        time.sleep(0.2)
    raise Failed("Linux never had a link-local address")


def sender4():
    s = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
    s.setsockopt(socket.IPPROTO_IP, socket.IP_MULTICAST_IF, socket.inet_aton(HOST))
    s.setsockopt(socket.IPPROTO_IP, socket.IP_MULTICAST_TTL, 1)
    s.bind((HOST, 0))
    s.settimeout(1.5)
    return s


def sender6():
    s = socket.socket(socket.AF_INET6, socket.SOCK_DGRAM)
    s.setsockopt(socket.IPPROTO_IPV6, socket.IPV6_MULTICAST_IF, ifindex())
    s.setsockopt(socket.IPPROTO_IPV6, socket.IPV6_MULTICAST_HOPS, 1)
    s.bind(("::", 0, 0, ifindex()))
    s.settimeout(1.5)
    return s


def echoed(s, group, port, text):
    """Whether the image echoes a datagram Linux sends to a group."""
    if ":" in group:
        s.sendto(text, (group, port, 0, ifindex()))
    else:
        s.sendto(text, (group, port))
    try:
        while True:
            reply, _ = s.recvfrom(256)
            if reply == b"echo:" + text:
                return True
    except TimeoutError:
        return False


def wait_records(fetch, start, wanted, seconds, what):
    """Waits for messages that `wanted` picks out, and returns them."""
    deadline = time.monotonic() + seconds
    while time.monotonic() < deadline:
        found = [m for m in fetch(start) if wanted(m)]
        if found:
            return found
        time.sleep(0.1)
    raise Failed(f"nothing for {what} in {seconds} s")


def joins_and_leaves(image, wire):
    """Version 3 and 2 of each: a leave and a join, each told twice within a second, as robustness 2 says."""
    for group, fetch, records, kind in [
        (GROUP4, lambda s: igmp_since(wire, s), records4, IGMPv3_MR),
        (GROUP6, lambda s: mld_since(wire, s), records6, ICMPv6MLReport2),
    ]:
        for command, record in [("leave", CHANGE_TO_INCLUDE), ("join", CHANGE_TO_EXCLUDE)]:
            start = time.monotonic()
            check(image.ask(f"{command} {group}") == f"{command} Ok(())", f"{command} {group}")
            time.sleep(2.5)
            told = [m for _, m in fetch(start) if isinstance(m, kind)]
            check(
                len(told) == 2 and all(records(m) == [(record, group)] for m in told),
                f"{command} of {group} told twice as record type {record}: {[records(m) for m in told]}",
            )


def traffic(image, args):
    s4, s6 = sender4(), sender6()
    check(echoed(s4, GROUP4, 5000, b"to the v4 group"), "a datagram from Linux to 239.1.2.3 is echoed")
    check(echoed(s6, GROUP6, 5001, b"to the v6 group"), "a datagram from Linux to ff12::4321 is echoed")
    before, _ = image.stats()
    for i in range(20):
        s4.sendto(b"not yours %d" % i, (OTHER4, 5000))
        s6.sendto(b"not yours %d" % i, (OTHER6, 5001, 0, ifindex()))
    check(not echoed(s4, OTHER4, 5000, b"last"), f"nothing to {OTHER4} is echoed")
    after, _ = image.stats()
    dropped = after - before
    if args.filter:
        check(dropped <= 2, f"the device's filter kept out 41 frames to groups it isn't in: {dropped} reached the stack")
    else:
        check(dropped >= 41, f"with no filter, the stack dropped all 41 itself: {dropped}")

    # Linux in groups, and the image sending to them.
    r4 = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
    r4.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
    r4.bind(("", 6000))
    r4.setsockopt(socket.IPPROTO_IP, socket.IP_ADD_MEMBERSHIP, socket.inet_aton(LINUX4) + socket.inet_aton(HOST))
    r4.setsockopt(socket.IPPROTO_IP, IP_RECVTTL, 1)
    r4.settimeout(5)
    r6 = socket.socket(socket.AF_INET6, socket.SOCK_DGRAM)
    r6.bind(("::", 6001))
    r6.setsockopt(
        socket.IPPROTO_IPV6,
        socket.IPV6_JOIN_GROUP,
        socket.inet_pton(socket.AF_INET6, LINUX6) + struct.pack("@I", ifindex()),
    )
    r6.setsockopt(socket.IPPROTO_IPV6, socket.IPV6_RECVHOPLIMIT, 1)
    r6.settimeout(5)
    check(image.ask(f"send {LINUX4} 6000") == "send Ok(())", "the image sends to Linux's IPv4 group")
    data, ancillary, _, sender = r4.recvmsg(256, 64)
    ttl = [struct.unpack("@i", d)[0] for level, kind, d in ancillary if kind == socket.IP_TTL]
    check(data == b"from hermes" and sender[0] == GUEST, "Linux's kernel takes it, as it's in that group")
    check(ttl == [1], f"with a TTL of 1: {ttl}")
    check(image.ask(f"send {LINUX6} 6001") == "send Ok(())", "the image sends to Linux's IPv6 group")
    data, ancillary, _, sender = r6.recvmsg(256, 64)
    hops = [struct.unpack("@i", d)[0] for level, kind, d in ancillary if kind == socket.IPV6_HOPLIMIT]
    check(data == b"from hermes" and sender[0].split("%")[0] == GUEST_LINK_LOCAL, "and Linux takes that too")
    check(hops == [1], f"with a hop limit of 1: {hops}")
    return s4, s6


def queries(image, wire, s4):
    igmp = lambda s: igmp_since(wire, s)  # noqa: E731
    mld = lambda s: mld_since(wire, s)  # noqa: E731

    # IGMPv3, general, allowing 2 s.
    start = time.monotonic()
    send_query(ipv4_query(IGMPv3_MQ(mrcode=20, gaddr="0.0.0.0", qrv=2, qqic=125)))
    found = wait_records(igmp, start, lambda m: isinstance(m[1], IGMPv3_MR), 3, "an IGMPv3 general query")
    dst, report = found[0]
    check(dst == "224.0.0.22", "an IGMPv3 report to 224.0.0.22")
    check(records4(report) == [(MODE_IS_EXCLUDE, GROUP4)], f"with its group as MODE_IS_EXCLUDE: {records4(report)}")

    # IGMPv3, about one group, to that group.
    start = time.monotonic()
    send_query(ipv4_query(IGMPv3_MQ(mrcode=10, gaddr=GROUP4, qrv=2, qqic=125), dst=GROUP4))
    found = wait_records(igmp, start, lambda m: isinstance(m[1], IGMPv3_MR), 2, "a group-specific query")
    check(records4(found[0][1]) == [(MODE_IS_EXCLUDE, GROUP4)], "a group-specific query answered for that group")

    # MLDv2, general.
    start = time.monotonic()
    send_query(ipv6_query(ICMPv6MLQuery2(mrd=2000, mladdr="::")))
    found = wait_records(mld, start, lambda m: isinstance(m[1], ICMPv6MLReport2), 3, "an MLDv2 general query")
    dst, report = found[0]
    check(dst == "ff02::16", "an MLDv2 report to ff02::16")
    check(
        sorted(records6(report)) == sorted([(MODE_IS_EXCLUDE, GROUP6), (MODE_IS_EXCLUDE, GUEST_SOLICITED)]),
        f"with its group and its solicited-node group, and not all nodes: {records6(report)}",
    )

    # An IGMPv2 querier: version 2 from now on.
    start = time.monotonic()
    send_query(ipv4_query(IGMP_MQ(mrcode=20, gaddr="0.0.0.0")))
    found = wait_records(igmp, start, lambda m: isinstance(m[1], IGMPv2_MR), 3, "an IGMPv2 query")
    dst, report = found[0]
    check(dst == GROUP4 and report.gaddr == GROUP4, "an IGMPv2 report, to its group")
    start = time.monotonic()
    check(image.ask(f"leave {GROUP4}") == "leave Ok(())", "leave while a version 2 querier's about")
    found = wait_records(igmp, start, lambda m: isinstance(m[1], IGMPv2_LG), 2, "an IGMPv2 leave")
    check(found[0][0] == "224.0.0.2" and found[0][1].gaddr == GROUP4, "an IGMPv2 leave, to all routers")
    check(not echoed(s4, GROUP4, 5000, b"after leaving"), "nothing to 239.1.2.3 echoed after leaving it")
    start = time.monotonic()
    check(image.ask(f"join {GROUP4}") == "join Ok(())", "join again")
    found = wait_records(igmp, start, lambda m: isinstance(m[1], IGMPv2_MR), 2, "an IGMPv2 join")
    check(echoed(s4, GROUP4, 5000, b"back again"), "and it's echoed again")

    # An MLDv1 querier.
    start = time.monotonic()
    send_query(ipv6_query(ICMPv6MLQuery(mrd=2000, mladdr="::")))
    found = wait_records(mld, start, lambda m: isinstance(m[1], ICMPv6MLReport), 3, "an MLDv1 query")
    dst, report = found[0]
    check(dst == GROUP6 and report.mladdr == GROUP6, "an MLDv1 report, to its group")
    start = time.monotonic()
    check(image.ask(f"leave {GROUP6}") == "leave Ok(())", "leave while an MLDv1 querier's about")
    found = wait_records(mld, start, lambda m: isinstance(m[1], ICMPv6MLDone), 2, "an MLDv1 done")
    check(found[0][0] == "ff02::2" and found[0][1].mladdr == GROUP6, "an MLDv1 done, to all routers")


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--filter", action="store_true", help="The image's device has a multicast filter.")
    args = parser.parse_args()
    wire = Wire()
    image = None
    try:
        subprocess.run(["ip", "route", "add", "224.0.0.0/4", "dev", TAP], check=False)
        wait_for_link_local()
        image = Image()
        joins_and_leaves(image, wire)
        s4, _ = traffic(image, args)
        queries(image, wire, s4)
    except (Failed, OSError) as error:
        print(f"FAIL: {error}", flush=True)
        return 1
    finally:
        if image:
            try:
                image.ask("done")
            except OSError:
                pass
        wire.stop()
    return 0


if __name__ == "__main__":
    sys.exit(main())

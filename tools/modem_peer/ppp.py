"""The network's end of a PPP link, written for these tests from the RFCs rather than from Hermes' code:
RFC 1662's framing, RFC 1661's LCP, RFC 1994's CHAP and RFC 1334's PAP as the authenticator, and RFC 1332's
IPCP with RFC 1877's DNS address as the end that assigns addresses. Above that it's a small IPv4 host of its
own: it answers pings, echoes UDP on port 7, and hands datagrams for other ports to services, such as a relay
to a server on the host.

It isn't pppd, which needs root for /dev/ppp; tests/cellular's `linux_ppp` has that, in a Linux machine of its
own. This one can be told to do what pppd won't, and keeps a record of what happened, for a test's peer script
to judge.
"""

import hashlib
import os
import struct
import threading
import time

FLAG = 0x7E
ESCAPE = 0x7D
LCP = 0xC021
PAP = 0xC023
CHAP = 0xC223
IPCP = 0x8021
IPV4 = 0x0021

CONF_REQ, CONF_ACK, CONF_NAK, CONF_REJ = 1, 2, 3, 4
TERM_REQ, TERM_ACK, CODE_REJ, PROTO_REJ = 5, 6, 7, 8
ECHO_REQ, ECHO_REP, DISCARD = 9, 10, 11


def _fcs_table():
    table = []
    for byte in range(256):
        value = byte
        for _ in range(8):
            value = (value >> 1) ^ 0x8408 if value & 1 else value >> 1
        table.append(value)
    return table


FCS_TABLE = _fcs_table()


def fcs16(data, fcs=0xFFFF):
    """RFC 1662 §C.2, by its table."""
    for byte in data:
        fcs = (fcs >> 8) ^ FCS_TABLE[(fcs ^ byte) & 0xFF]
    return fcs


def encode(protocol, payload, accm=0xFFFFFFFF, acfc=False, pfc=False, corrupt=False):
    if protocol == LCP:
        accm, acfc, pfc = 0xFFFFFFFF, False, False
    body = b"" if acfc else b"\xff\x03"
    body += bytes([protocol]) if pfc and protocol < 0x100 else struct.pack(">H", protocol)
    body += payload
    fcs = fcs16(body) ^ 0xFFFF
    if corrupt:
        fcs ^= 0x0100
    body += struct.pack("<H", fcs)
    out = bytearray([FLAG])
    for byte in body:
        if byte in (FLAG, ESCAPE) or (byte < 0x20 and accm >> byte & 1):
            out += bytes([ESCAPE, byte ^ 0x20])
        else:
            out.append(byte)
    out.append(FLAG)
    return bytes(out)


class Decoder:
    def __init__(self):
        self.frame = bytearray()
        self.escaped = False
        self.bad_fcs = 0

    def feed(self, data):
        frames = []
        for byte in data:
            if byte == FLAG:
                if len(self.frame) >= 4 and not self.escaped:
                    if fcs16(self.frame) == 0xF0B8:
                        frames.append(self._parse(bytes(self.frame[:-2])))
                    else:
                        self.bad_fcs += 1
                self.frame.clear()
                self.escaped = False
            elif byte == ESCAPE:
                self.escaped = True
            else:
                self.frame.append(byte ^ 0x20 if self.escaped else byte)
                self.escaped = False
        return [f for f in frames if f]

    @staticmethod
    def _parse(frame):
        if frame[:2] == b"\xff\x03":
            frame = frame[2:]
        if not frame:
            return None
        if frame[0] & 1:
            return frame[0], frame[1:]
        if len(frame) < 2:
            return None
        return (frame[0] << 8) | frame[1], frame[2:]


def packet(code, ident, data=b""):
    return struct.pack(">BBH", code, ident, len(data) + 4) + data


def options(data):
    found = []
    while data:
        if len(data) < 2 or data[1] < 2 or data[1] > len(data):
            return None
        found.append((data[0], data[2 : data[1]]))
        data = data[data[1] :]
    return found


def option(kind, value):
    return bytes([kind, len(value) + 2]) + value


def checksum(data):
    if len(data) % 2:
        data += b"\0"
    total = sum(struct.unpack(f">{len(data) // 2}H", data))
    while total >> 16:
        total = (total & 0xFFFF) + (total >> 16)
    return ~total & 0xFFFF


def ipv4(src, dst, protocol, payload, ident=0):
    header = struct.pack(">BBHHHBBH4s4s", 0x45, 0, 20 + len(payload), ident, 0, 64, protocol, 0, src, dst)
    header = header[:10] + struct.pack(">H", checksum(header)) + header[12:]
    return header + payload


def udp(src, dst, sport, dport, data):
    header = struct.pack(">HHHH", sport, dport, 8 + len(data), 0)
    pseudo = src + dst + struct.pack(">BBH", 0, 17, 8 + len(data))
    value = checksum(pseudo + header + data) or 0xFFFF
    return header[:6] + struct.pack(">H", value) + data


def address(text):
    return bytes(int(part) for part in text.split("."))


class PppPeer:
    """See the module's description. `write` sends bytes on the line; `feed` is given what comes back."""

    def __init__(
        self,
        write,
        auth="chap",
        user=b"hermes",
        secret=b"secret",
        local="10.64.0.1",
        remote="10.64.0.2",
        dns="10.64.0.53",
        log=print,
        corrupt_once=True,
    ):
        self.write_line = write
        self.auth = auth
        self.user = user
        self.secret = secret
        self.local = address(local)
        self.remote = address(remote)
        self.dns = address(dns)
        self.log = log
        self.corrupt_once = corrupt_once
        self.lock = threading.RLock()
        self.decoder = Decoder()
        self.magic = int.from_bytes(os.urandom(4), "big") | 1
        self.their_magic = None
        self.tx_accm = 0xFFFFFFFF
        self.tx_acfc = False
        self.tx_pfc = False
        self.next_id = 1
        self.lcp_request_id = None
        self.lcp_ours = self.lcp_theirs = False
        self.ipcp_request_id = None
        self.ipcp_ours = self.ipcp_theirs = False
        self.authenticated = False
        self.challenge = None
        self.events = []
        self.counts = {}
        self.echo_sent = set()
        self.corrupt_id = 0xEE
        self.services = {7: self._echo_service}
        self.closed = False
        self.running = True
        self.thread = threading.Thread(target=self._timer, daemon=True)

    # Bookkeeping.

    def event(self, name):
        with self.lock:
            if name not in self.events:
                self.log(f"ppp: {name}")
            self.events.append(name)

    def count(self, name):
        with self.lock:
            self.counts[name] = self.counts.get(name, 0) + 1

    def ident(self):
        self.next_id = (self.next_id + 1) & 0xFF
        return self.next_id

    @property
    def lcp_open(self):
        return self.lcp_ours and self.lcp_theirs

    @property
    def ipcp_open(self):
        return self.ipcp_ours and self.ipcp_theirs

    def send(self, protocol, payload, corrupt=False):
        accm, acfc, pfc = (self.tx_accm, self.tx_acfc, self.tx_pfc) if self.lcp_open else (0xFFFFFFFF, False, False)
        self.write_line(encode(protocol, payload, accm, acfc, pfc, corrupt))

    def start(self):
        with self.lock:
            self._lcp_request()
        self.thread.start()

    def stop(self):
        self.running = False

    def _timer(self):
        tries = 0
        while self.running:
            time.sleep(1.0)
            with self.lock:
                if self.closed:
                    continue
                tries += 1
                if not self.lcp_ours and tries < 30:
                    self._lcp_request()
                elif self.lcp_open and self.authenticated and not self.ipcp_ours:
                    self._ipcp_request()
                if self.lcp_open:
                    ident = self.ident()
                    self.echo_sent.add(ident)
                    self.send(LCP, packet(ECHO_REQ, ident, struct.pack(">I", self.magic)))

    # LCP.

    def _lcp_request(self):
        self.lcp_request_id = self.ident()
        opts = option(2, b"\0\0\0\0") + option(5, struct.pack(">I", self.magic))
        if self.auth == "chap":
            opts += option(3, b"\xc2\x23\x05")
        elif self.auth == "pap":
            opts += option(3, b"\xc0\x23")
        self.lcp_options = opts
        self.send(LCP, packet(CONF_REQ, self.lcp_request_id, opts))

    def feed(self, data):
        with self.lock:
            for protocol, payload in self.decoder.feed(data):
                self._frame(protocol, payload)

    def _frame(self, protocol, payload):
        if protocol == LCP:
            self._lcp(payload)
        elif not self.lcp_open:
            self.count("before-lcp")
        elif protocol == CHAP:
            self._chap(payload)
        elif protocol == PAP:
            self._pap(payload)
        elif protocol == IPCP:
            self._ipcp(payload)
        elif protocol == IPV4:
            if self.ipcp_open:
                self._ip(payload)
            else:
                self.count("ip-before-ipcp")
        else:
            self.send(LCP, packet(PROTO_REJ, self.ident(), struct.pack(">H", protocol) + payload[:1000]))

    def _lcp(self, payload):
        if len(payload) < 4:
            return
        code, ident, length = struct.unpack(">BBH", payload[:4])
        data = payload[4:length]
        if code == CONF_REQ and self.closed:
            # The client starting again after ending it: so does this end.
            self.event("restarted by the client")
            self.closed = False
            self.lcp_ours = self.lcp_theirs = self.ipcp_ours = self.ipcp_theirs = False
            self.authenticated = False
            self.corrupt_once = False
            self._lcp_request()
        if code == CONF_REQ:
            opts = options(data)
            if opts is None:
                self.count("malformed")
                return
            reject, nak = b"", b""
            accm, acfc, pfc, magic = 0xFFFFFFFF, False, False, None
            for kind, value in opts:
                if kind == 1 and len(value) == 2:
                    pass
                elif kind == 2 and len(value) == 4:
                    accm = struct.unpack(">I", value)[0]
                elif kind == 5 and len(value) == 4:
                    magic = struct.unpack(">I", value)[0]
                    if magic == self.magic:
                        nak += option(5, os.urandom(4))
                elif kind == 7 and not value:
                    pfc = True
                elif kind == 8 and not value:
                    acfc = True
                else:
                    reject += option(kind, value)
            if reject:
                self.send(LCP, packet(CONF_REJ, ident, reject))
            elif nak:
                self.send(LCP, packet(CONF_NAK, ident, nak))
            else:
                self.send(LCP, packet(CONF_ACK, ident, data))
                was_open = self.lcp_open
                self.tx_accm, self.tx_acfc, self.tx_pfc, self.their_magic = accm, acfc, pfc, magic
                self.lcp_theirs = True
                self.event(f"client lcp accm={accm:#x} magic={'yes' if magic else 'no'}")
                if not was_open:
                    self._lcp_maybe_open()
        elif code == CONF_ACK and ident == self.lcp_request_id and data == self.lcp_options:
            self.lcp_ours = True
            self._lcp_maybe_open()
        elif code in (CONF_NAK, CONF_REJ) and ident == self.lcp_request_id:
            self.event(f"client {'naked' if code == CONF_NAK else 'rejected'} lcp {data.hex()}")
            if code == CONF_REJ and any(kind == 3 for kind, _ in options(data) or []):
                self.auth = None
            self._lcp_request()
        elif code == TERM_REQ:
            self.send(LCP, packet(TERM_ACK, ident))
            self.event("terminated by the client")
            self.closed = True
            self.lcp_ours = self.lcp_theirs = self.ipcp_ours = self.ipcp_theirs = False
        elif code == ECHO_REQ and self.lcp_open:
            self.count("echo-request")
            self.send(LCP, packet(ECHO_REP, ident, struct.pack(">I", self.magic) + data[4:]))
        elif code == ECHO_REP:
            if ident == self.corrupt_id:
                self.event("answered the corrupted frame")
            elif ident in self.echo_sent and data[:4] == struct.pack(">I", self.their_magic or 0):
                self.count("echo-reply")
        elif code == PROTO_REJ:
            self.event(f"protocol {data[:2].hex()} rejected by the client")
        elif code == CODE_REJ:
            self.event("code rejected by the client")

    def _lcp_maybe_open(self):
        if not self.lcp_open:
            return
        self.event("lcp open")
        if self.auth == "chap":
            self.challenge = os.urandom(16)
            self.chap_id = self.ident()
            self.send(CHAP, packet(1, self.chap_id, bytes([16]) + self.challenge + b"network"))
        elif self.auth == "pap":
            pass
        else:
            self._authenticated()

    def _authenticated(self):
        self.authenticated = True
        self.event("authenticated")
        self._ipcp_request()

    # Authentication, as the end that asks.

    def _chap(self, payload):
        code, ident, length = struct.unpack(">BBH", payload[:4])
        data = payload[4:length]
        if code != 2 or self.challenge is None or ident != self.chap_id:
            return
        size = data[0]
        response, name = data[1 : 1 + size], data[1 + size :]
        expected = hashlib.md5(bytes([ident]) + self.secret + self.challenge).digest()
        if response == expected and name == self.user:
            self.send(CHAP, packet(3, ident, b"welcome"))
            if not self.authenticated:
                self._authenticated()
        else:
            self.event("chap response wrong")
            self.send(CHAP, packet(4, ident, b"no"))

    def _pap(self, payload):
        code, ident, length = struct.unpack(">BBH", payload[:4])
        data = payload[4:length]
        if code != 1:
            return
        user = data[1 : 1 + data[0]]
        rest = data[1 + data[0] :]
        password = rest[1 : 1 + rest[0]]
        if user == self.user and password == self.secret:
            self.send(PAP, packet(2, ident, b"\0"))
            if not self.authenticated:
                self._authenticated()
        else:
            self.event("pap refused")
            self.send(PAP, packet(3, ident, b"\0"))

    # IPCP, as the end that has the addresses.

    def _ipcp_request(self):
        self.ipcp_request_id = self.ident()
        self.ipcp_options = option(3, self.local)
        self.send(IPCP, packet(CONF_REQ, self.ipcp_request_id, self.ipcp_options))

    def _ipcp(self, payload):
        if not self.authenticated:
            self.count("ipcp-before-auth")
            return
        code, ident, length = struct.unpack(">BBH", payload[:4])
        data = payload[4:length]
        if code == CONF_REQ:
            reject, nak = b"", b""
            for kind, value in options(data) or []:
                if kind == 3:
                    if value != self.remote:
                        nak += option(3, self.remote)
                elif kind == 129:
                    if value != self.dns:
                        nak += option(129, self.dns)
                else:
                    reject += option(kind, value)
            if reject:
                self.send(IPCP, packet(CONF_REJ, ident, reject))
            elif nak:
                self.send(IPCP, packet(CONF_NAK, ident, nak))
            else:
                self.send(IPCP, packet(CONF_ACK, ident, data))
                self.ipcp_theirs = True
                self._ipcp_maybe_open()
        elif code == CONF_ACK and ident == self.ipcp_request_id and data == self.ipcp_options:
            self.ipcp_ours = True
            self._ipcp_maybe_open()
        elif code == TERM_REQ:
            self.send(IPCP, packet(TERM_ACK, ident))

    def _ipcp_maybe_open(self):
        if not self.ipcp_open:
            return
        self.event("ipcp open")
        if self.corrupt_once:
            self.corrupt_once = False
            self.echo_sent.add(self.corrupt_id)
            self.send(LCP, packet(ECHO_REQ, self.corrupt_id, struct.pack(">I", self.magic)), corrupt=True)

    # IPv4, as a host of its own.

    def _ip(self, data):
        if len(data) < 20 or data[0] >> 4 != 4 or checksum(data[: (data[0] & 15) * 4]) != 0:
            self.count("bad-ip")
            return
        header = (data[0] & 15) * 4
        total = struct.unpack(">H", data[2:4])[0]
        protocol, src, dst = data[9], data[12:16], data[16:20]
        body = data[header:total]
        if src != self.remote:
            self.count("ip-from-elsewhere")
            return
        if protocol == 1 and body[:1] == b"\x08" and dst == self.local:
            self.count("icmp-echo")
            reply = b"\x00\x00\x00\x00" + body[4:]
            reply = reply[:2] + struct.pack(">H", checksum(reply)) + reply[4:]
            self.send_ip(1, reply)
        elif protocol == 17 and len(body) >= 8:
            sport, dport = struct.unpack(">HH", body[:4])
            payload = body[8:]
            service = self.services.get(dport)
            if service is None:
                self.count(f"udp-unserved-{dport}")
                return
            self.count(f"udp-{dport}")
            service(self, sport, dport, payload)
        else:
            self.count(f"ip-protocol-{protocol}")

    def send_ip(self, protocol, payload, dst=None):
        with self.lock:
            self.send(IPV4, ipv4(self.local, dst or self.remote, protocol, payload, self.ident()))

    def send_udp(self, sport, dport, data):
        self.send_ip(17, udp(self.local, self.remote, sport, dport, data))

    @staticmethod
    def _echo_service(peer, sport, dport, payload):
        peer.send_udp(dport, sport, payload)


class UdpRelay:
    """Datagrams to `port` of the peer's address go to a server on the host, and its answers come back from
    there: how a server on the host is reached across the link, as a network's NAT would have it."""

    def __init__(self, peer, port, target):
        import socket

        self.peer = peer
        self.port = port
        self.target = target
        self.sockets = {}
        self.socket_module = socket
        peer.services[port] = self

    def __call__(self, peer, sport, dport, payload):
        sock = self.sockets.get(sport)
        if sock is None:
            sock = self.socket_module.socket(self.socket_module.AF_INET, self.socket_module.SOCK_DGRAM)
            sock.bind(("127.0.0.1", 0))
            self.sockets[sport] = sock
            threading.Thread(target=self._back, args=(sock, sport), daemon=True).start()
        sock.sendto(payload, self.target)

    def _back(self, sock, sport):
        while True:
            try:
                data, _ = sock.recvfrom(65535)
            except OSError:
                return
            self.peer.send_udp(self.port, sport, data)


def coap_hello(peer, sport, dport, payload):
    """A CoAP server of one resource, /hello, as RFC 7252 lays its messages out: a confirmable GET is answered
    in its ACK with 2.05 and the text."""
    if len(payload) < 4 or payload[0] >> 6 != 1:
        return
    kind, token_length = (payload[0] >> 4) & 3, payload[0] & 15
    code, message_id = payload[1], payload[2:4]
    token = payload[4 : 4 + token_length]
    at, number, path = 4 + token_length, 0, []
    while at < len(payload) and payload[at] != 0xFF:
        delta, length = payload[at] >> 4, payload[at] & 15
        at += 1
        if delta == 13:
            delta, at = payload[at] + 13, at + 1
        if length == 13:
            length, at = payload[at] + 13, at + 1
        number += delta
        if number == 11:
            path.append(payload[at : at + length].decode())
        at += length
    peer.count("coap-request")
    found = code == 0x01 and path == ["hello"]
    reply_code = 0x45 if found else 0x84
    body = b"\xffhello from the network" if found else b""
    reply_kind = 2 if kind == 0 else 1
    reply = bytes([0x40 | reply_kind << 4 | token_length, reply_code]) + message_id + token + body
    peer.send_udp(dport, sport, reply)

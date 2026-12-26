"""The far end for network tests: real sockets on the host's real TCP/IP stack, for an image in QEMU to talk to.

An image on `-netdev user` reaches this at 10.0.2.2, or fec0::2 on IPv6, which QEMU's slirp turns into the
host's loopback, so nothing here goes near the outside world. Which port is the one thing an image can't know
in advance, with tests running side by side, so the control port is in the low two bytes of its MAC address:
see `mac`. It asks there for the others, and for what can only be done from out here, such as connecting in
to it through `hostfwd`, or a flood.

Whatever goes wrong on this side goes in `problems`, which fails the run, as an image can't always know.

The `raw` socket is different: with `-netdev socket,connect=...` QEMU's frames come here, 4 bytes of length and
then a frame, so a test can send what no real stack would. See `RawPeer`.
"""

import base64
import hashlib
import http.server
import os
import random
import re
import socket
import socketserver
import struct
import subprocess
import sys
import tempfile
import threading
import time
import zlib

import dtls_peer
import h2_peer
import hawkbit_peer
import mcumgr_peer
import ssh_peer
import syslog_peer
import telnet_peer
import tls_peer
import wg_peer

BIND_V4 = "127.0.0.1"
BIND_V6 = "::1"
MONITOR_PROMPT = b"(qemu) "


def stream_bytes(length, seed):
    """The bytes both ends agree on, which have to come out the same in the image's Rust."""
    state = (seed | 1) & 0xFFFFFFFF
    out = bytearray(length)
    for index in range(length):
        state ^= (state << 13) & 0xFFFFFFFF
        state ^= state >> 17
        state ^= (state << 5) & 0xFFFFFFFF
        out[index] = state & 0xFF
    return bytes(out)


def read_line(sock, limit=256):
    """Reads to a newline, a byte at a time, so that nothing behind it is taken."""
    line = b""
    while not line.endswith(b"\n"):
        byte = sock.recv(1)
        if not byte:
            break
        line += byte
        if len(line) > limit:
            raise ValueError(f"a line of {line!r}")
    return line.decode("ascii", "replace").strip()


def read_exactly(sock, count):
    chunks = []
    while count:
        chunk = sock.recv(min(count, 65536))
        if not chunk:
            break
        chunks.append(chunk)
        count -= len(chunk)
    return b"".join(chunks)


class Service:
    """A listening TCP socket on each loopback address the host has, the same port on both, and a thread per
    connection. If a host has no IPv6 at all, it's just the one."""

    def __init__(self, peer, handler, port=0):
        self.peer = peer
        self.handler = handler
        self.socket_v4 = socket.create_server((BIND_V4, port))
        self.port = self.socket_v4.getsockname()[1]
        self.socket_v6 = None
        for _ in range(1):
            try:
                self.socket_v6 = socket.create_server((BIND_V6, self.port), family=socket.AF_INET6)
            except OSError:
                pass
        for listening in (self.socket_v4, self.socket_v6):
            if listening:
                threading.Thread(target=self._accepts, args=(listening,), daemon=True).start()

    def _accepts(self, listening):
        while True:
            try:
                connection, _ = listening.accept()
            except OSError:
                return
            threading.Thread(target=self._run, args=(connection,), daemon=True).start()

    def _run(self, connection):
        with connection:
            try:
                self.handler(connection)
            except OSError as error:
                # It's for the image's side to say if this matters: tests of resets end like this.
                self.peer.note(f"{self.handler.__name__}: {error}")
            except Exception as error:  # pylint: disable=broad-except
                self.peer.problem(f"{self.handler.__name__}: {error!r}")


class Udp:
    """A UDP socket on each loopback address, with a thread for each."""

    def __init__(self, peer, handler, port=0):
        self.peer = peer
        self.handler = handler
        self.socket_v4 = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
        self.socket_v4.bind((BIND_V4, port))
        self.port = self.socket_v4.getsockname()[1]
        self.socket_v6 = None
        try:
            self.socket_v6 = socket.socket(socket.AF_INET6, socket.SOCK_DGRAM)
            self.socket_v6.bind((BIND_V6, self.port))
        except OSError:
            self.socket_v6 = None
        for bound in (self.socket_v4, self.socket_v6):
            if bound:
                threading.Thread(target=self._receives, args=(bound,), daemon=True).start()

    def _receives(self, bound):
        while True:
            try:
                data, source = bound.recvfrom(65535)
            except OSError:
                return
            try:
                self.handler(bound, data, source)
            except Exception as error:  # pylint: disable=broad-except
                self.peer.problem(f"{self.handler.__name__}: {error!r}")


# DNS, by hand: the only names there are, and what happens for each.
DNS_A = {"host.test": "192.0.2.10", "www.host.test": "192.0.2.11"}
DNS_AAAA = {"host.test": "2001:db8::10"}
DNS_CNAME = {"alias.host.test": "www.host.test"}


def dns_name_bytes(name):
    out = b""
    for label in name.split("."):
        out += bytes([len(label)]) + label.encode()
    return out + b"\0"


def dns_answer(request):
    """The answer to a DNS request, with compression pointers as a real server has them."""
    (txid, flags, questions) = struct.unpack("!HHH", request[:6])
    if flags & 0x8000 or questions != 1:
        return None
    at = 12
    labels = []
    while request[at]:
        length = request[at]
        labels.append(request[at + 1 : at + 1 + length].decode())
        at += 1 + length
    name = ".".join(labels).lower()
    question = request[12 : at + 5]
    qtype = struct.unpack("!H", request[at + 1 : at + 3])[0]
    answers = []
    # A pointer to the name in the question.
    pointer = struct.pack("!H", 0xC00C)
    follow = DNS_CNAME.get(name)
    owner = pointer
    target = name
    if follow:
        answers.append(owner + struct.pack("!HHIH", 5, 1, 300, len(dns_name_bytes(follow))) + dns_name_bytes(follow))
        # It would be the name just written; a real server's pointer would go there, and this is simplest.
        owner = dns_name_bytes(follow)
        target = follow
    if qtype == 1 and target in DNS_A:
        data = socket.inet_aton(DNS_A[target])
        answers.append(owner + struct.pack("!HHIH", 1, 1, 300, 4) + data)
    elif qtype == 28 and target in DNS_AAAA:
        data = socket.inet_pton(socket.AF_INET6, DNS_AAAA[target])
        answers.append(owner + struct.pack("!HHIH", 28, 1, 300, 16) + data)
    known = target in DNS_A or target in DNS_AAAA
    rcode = 0 if known else 3
    header = struct.pack("!HHHHHH", txid, 0x8180 | rcode, 1, len(answers), 0, 0)
    return header + question + b"".join(answers)


# SNTP's epoch is 1900.
SNTP_EPOCH = 2208988800


def sntp_answer(request, now):
    if len(request) < 48 or (request[0] & 7) != 3:
        return None
    transmit = int(now) + SNTP_EPOCH
    fraction = int((now - int(now)) * (1 << 32))
    return (
        bytes([0x24, 2, 6, 0xEC])
        + b"\0" * 8
        + b"HOST"
        + struct.pack("!II", transmit, fraction)
        + request[40:48]
        + struct.pack("!II", transmit, fraction)
        + struct.pack("!II", transmit, fraction)
    )


class HttpHandler(http.server.BaseHTTPRequestHandler):
    """Python's own HTTP server, so what's being checked is someone else's reading of the protocol."""

    protocol_version = "HTTP/1.1"

    def log_message(self, format, *args):  # pylint: disable=redefined-builtin
        pass

    def do_GET(self):  # pylint: disable=invalid-name
        if self.path == "/hello":
            body = b"hello from python\n"
            self.send_response(200)
            self.send_header("Content-Type", "text/plain")
            self.send_header("Content-Length", str(len(body)))
            self.send_header("X-Long-Header", "x" * 200)
            self.end_headers()
            self.wfile.write(body)
        elif self.path == "/chunked":
            self.send_response(200)
            self.send_header("Transfer-Encoding", "chunked")
            self.end_headers()
            for piece in (b"first ", b"second ", b"third"):
                self.wfile.write(b"%x\r\n%s\r\n" % (len(piece), piece))
            self.wfile.write(b"0\r\n\r\n")
        elif self.path == "/long":
            body = stream_bytes(100_000, 77)
            self.send_response(200)
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)
        elif self.path == "/redirect":
            self.send_response(302)
            self.send_header("Location", "/hello")
            self.send_header("Content-Length", "0")
            self.end_headers()
        else:
            self.send_error(404)

    def do_POST(self):  # pylint: disable=invalid-name
        length = int(self.headers.get("Content-Length", 0))
        body = self.rfile.read(length)
        reply = b"got %d crc=%08x" % (len(body), zlib.crc32(body))
        self.send_response(200)
        self.send_header("Content-Length", str(len(reply)))
        self.end_headers()
        self.wfile.write(reply)


class ThreadedHttp(socketserver.ThreadingMixIn, http.server.HTTPServer):
    daemon_threads = True


class ThreadedHttp6(ThreadedHttp):
    address_family = socket.AF_INET6


def http_get(host, port, path, headers=None):
    """What Python's HTTP client makes of an HTTP server, at the image's end this time."""
    import http.client  # pylint: disable=import-outside-toplevel

    connection = http.client.HTTPConnection(host, port, timeout=30)
    connection.request("GET", path, headers=headers or {})
    response = connection.getresponse()
    body = response.read()
    connection.close()
    return response.status, dict(response.getheaders()), body


def http_post(host, port, path, body):
    import http.client  # pylint: disable=import-outside-toplevel

    connection = http.client.HTTPConnection(host, port, timeout=30)
    connection.request("POST", path, body=body)
    response = connection.getresponse()
    reply = response.read()
    connection.close()
    return response.status, reply


WS_GUID = b"258EAFA5-E914-47DA-95CA-C5AB0DC85B11"


def ws_read_frame(connection):
    """A frame from a client, which has to be masked. Returns the opcode and the data."""
    head = read_exactly(connection, 2)
    if len(head) < 2:
        return None, None
    opcode = head[0] & 0x0F
    masked = head[1] & 0x80
    length = head[1] & 0x7F
    if not masked:
        raise ValueError("a client's frame has to be masked")
    if length == 126:
        length = struct.unpack("!H", read_exactly(connection, 2))[0]
    elif length == 127:
        length = struct.unpack("!Q", read_exactly(connection, 8))[0]
    mask = read_exactly(connection, 4)
    data = bytes(b ^ mask[i % 4] for i, b in enumerate(read_exactly(connection, length)))
    return opcode, data


def ws_write_frame(connection, opcode, data, last=True):
    head = bytes([(0x80 if last else 0) | opcode])
    if len(data) < 126:
        head += bytes([len(data)])
    elif len(data) < 65536:
        head += bytes([126]) + struct.pack("!H", len(data))
    else:
        head += bytes([127]) + struct.pack("!Q", len(data))
    connection.sendall(head + data)


def tftp_rrq(sock, source, data, blocksize=512):
    """Serves one read to `source` from a new socket, with retransmission a real server would do."""
    block = 1
    at = 0
    while True:
        piece = data[at : at + blocksize]
        packet = struct.pack("!HH", 3, block & 0xFFFF) + piece
        for _ in range(8):
            sock.sendto(packet, source)
            sock.settimeout(1.0)
            try:
                reply, _ = sock.recvfrom(1024)
            except socket.timeout:
                continue
            if len(reply) >= 4 and struct.unpack("!HH", reply[:4]) == (4, block & 0xFFFF):
                break
        else:
            raise TimeoutError("no acknowledgment")
        at += len(piece)
        block += 1
        if len(piece) < blocksize:
            return


class Peer:
    """All of it, for one run of one image."""

    def __init__(self, directory=None):
        # For slirp's own TFTP server, with one file in it that both ends can work out.
        self.directory = directory or tempfile.mkdtemp()
        with open(os.path.join(self.directory, "from-slirp.bin"), "wb") as file:
            file.write(stream_bytes(5000, 3))
        self.problems = []
        self.notes = []
        self.lock = threading.Lock()
        self.hostfwd_ready = threading.Event()
        self.hostfwd = {}
        self.tftp_files = {}
        self.written = {}
        self.floods = {}
        self.dropped_coap = set()
        self.echo = Service(self, self.handle_echo)
        self.source = Service(self, self.handle_source)
        self.sink = Service(self, self.handle_sink)
        self.quiet = Service(self, self.handle_quiet)
        self.resets = Service(self, self.handle_reset)
        self.mqtt = Service(self, self.handle_mqtt)
        self.websocket = Service(self, self.handle_websocket)
        self.udp_echo = Udp(self, self.handle_udp_echo)
        self.dns = Udp(self, self.handle_dns)
        self.sntp = Udp(self, self.handle_sntp)
        self.coap = Udp(self, self.handle_coap)
        self.tftp = Udp(self, self.handle_tftp)
        self.hawkbit = hawkbit_peer.HawkbitServer()
        self.syslog_received = syslog_peer.Receiver()
        self.syslog = Udp(self, lambda bound, data, source: self.syslog_received.take(data))
        self.mavlink = MavlinkGcs(self)
        self.mavlink_udp = Udp(self, self.mavlink.handle)
        self.http = ThreadedHttp((BIND_V4, 0), HttpHandler)
        threading.Thread(target=self.http.serve_forever, daemon=True).start()
        self.http_port = self.http.server_address[1]
        self.has_v6 = self.echo.socket_v6 is not None
        self.mqtt_subscriptions = {}
        self.tls = tls_peer.TlsServices(self, Service, ThreadedHttp, HttpHandler, stream_bytes)
        self.dtls = dtls_peer.DtlsServices(self)
        self.h2 = h2_peer.H2Services(self, stream_bytes)
        self.ssh = ssh_peer.SshServices(self)
        self.wg = wg_peer.WgServices(self)
        self.control = Service(self, self.handle_control)
        self.raw = None

    def mac(self):
        """The MAC address that tells an image the control port."""
        port = self.control.port
        return f"52:54:00:77:{port >> 8:02x}:{port & 0xff:02x}"

    def problem(self, text):
        with self.lock:
            self.problems.append(text)

    def note(self, text):
        with self.lock:
            self.notes.append(text)

    def set_hostfwd(self, table):
        """The host's port for each (protocol, guest port), from what QEMU's monitor says."""
        self.hostfwd = table
        self.hostfwd_ready.set()

    def host_port(self, protocol, guest_port):
        if not self.hostfwd_ready.wait(timeout=60):
            raise TimeoutError("nothing about hostfwd")
        return self.hostfwd[(protocol, guest_port)]

    # The image talking to services.

    def handle_control(self, connection):
        while True:
            line = read_line(connection)
            if not line:
                return
            connection.sendall((self.command(line) + "\n").encode())

    def command(self, line):
        words = line.split()
        name = words[0]
        if name == "ports":
            return " ".join(
                f"{key}={value}"
                for key, value in (
                    ("echo", self.echo.port),
                    ("source", self.source.port),
                    ("sink", self.sink.port),
                    ("quiet", self.quiet.port),
                    ("resets", self.resets.port),
                    ("udp", self.udp_echo.port),
                    ("dns", self.dns.port),
                    ("sntp", self.sntp.port),
                    ("coap", self.coap.port),
                    ("tftp", self.tftp.port),
                    ("syslog", self.syslog.port),
                    ("hawkbit", self.hawkbit.port),
                    ("http", self.http_port),
                    ("mqtt", self.mqtt.port),
                    ("ws", self.websocket.port),
                    ("mavlink", self.mavlink_udp.port),
                    ("v6", int(self.has_v6)),
                )
            )
        if name == "closed":
            # A port nothing's listening on. It might get taken by something else on the host in the
            # moment after this, for which the image's test would see something other than refused.
            with socket.create_server((BIND_V4, 0)) as bound:
                return str(bound.getsockname()[1])
        if name == "connect":
            return self.connect_in(int(words[1]), int(words[2]), int(words[3]))
        if name == "udp-in":
            return self.udp_in(int(words[1]), words[2])
        if name == "flood":
            return self.start_flood(int(words[1]))
        if name == "stop-flood":
            return self.stop_flood(int(words[1]))
        if name == "http-in":
            return self.http_in(int(words[1]))
        if name == "time":
            return str(int(time.time()))
        if name == "tftp-put":
            self.tftp_files[words[1]] = stream_bytes(int(words[2]), int(words[3]))
            return "ok"
        if name == "tftp-written":
            data = self.written.get(words[1])
            return "none" if data is None else f"{len(data)} crc={zlib.crc32(data):08x}"
        if name == "telnet":
            # A session with the shell over telnet through hostfwd: words[2] is "negotiate" or "nc".
            port = self.host_port("tcp", int(words[1]))
            session = telnet_peer.negotiate if words[2] == "negotiate" else telnet_peer.with_nc
            problems = session(port, words[3])
            return "ok" if not problems else ("bad " + "; ".join(problems).replace("\n", " "))[:900]
        if name == "hawkbit-deploy":
            return self.hawkbit.deploy(words[1], int(words[2]))
        if name == "hawkbit-feedback":
            problems = self.hawkbit.problems
            return self.hawkbit.last_feedback() if not problems else ("bad " + "; ".join(problems))[:900]
        if name == "mcumgr":
            # MCUmgr's other groups, over UDP through hostfwd to words[1].
            problems, crc = mcumgr_peer.scenario(self.host_port("udp", int(words[1])))
            return f"ok crc={crc:08x}" if not problems else ("bad " + "; ".join(problems))[:900]
        if name == "syslog":
            # The Nth message that came to the syslog port, as its parts, or why it isn't one.
            with self.lock:
                return self.syslog_received.describe(int(words[1]))
        if name == "mavlink-verdict":
            return self.mavlink.verdict()
        if name == "mqtt-publish":
            return self.mqtt_publish_to_clients(words[1], words[2])
        if name.startswith("wg-"):
            return self.wg.command(words)
        if name.startswith("ssh-"):
            return self.ssh.command(words)
        if name.startswith("h2-"):
            return self.h2.command(words)
        if name.startswith("dtls-"):
            return self.dtls.command(words)
        if name.startswith(("tls-", "tls12-")):
            return self.tls.command(words)
        return f"unknown {name}"

    def connect_in(self, guest_port, length, seed):
        """Connects to the image through `hostfwd`, sends a stream, and has to get it all back."""
        port = self.host_port("tcp", guest_port)
        sent = stream_bytes(length, seed)
        with socket.create_connection((BIND_V4, port), timeout=60) as connection:
            result = {}

            def writer():
                connection.sendall(sent)
                connection.shutdown(socket.SHUT_WR)

            thread = threading.Thread(target=writer, daemon=True)
            thread.start()
            got = bytearray()
            while True:
                chunk = connection.recv(65536)
                if not chunk:
                    break
                got += chunk
            thread.join(timeout=60)
            result["ok"] = bytes(got) == sent
        if not result["ok"]:
            self.problem(f"connecting in, {length} bytes sent and {len(got)} came back different")
            return "bad"
        return f"ok crc={zlib.crc32(sent):08x}"

    def udp_in(self, guest_port, text):
        port = self.host_port("udp", guest_port)
        with socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as sock:
            sock.settimeout(30)
            sock.sendto(text.encode(), (BIND_V4, port))
            reply, _ = sock.recvfrom(65535)
        return reply.decode("ascii", "replace")

    def http_in(self, guest_port):
        """Python's HTTP client against the image's server."""
        port = self.host_port("tcp", guest_port)
        status, headers, body = http_get(BIND_V4, port, "/from-host", {"X-Asked": "by python"})
        if status != 200 or body != b"you asked for /from-host with by python":
            self.problem(f"http-in got {status} {headers} {body!r}")
            return "bad"
        status, reply = http_post(BIND_V4, port, "/post", b"posted " * 1000)
        if status != 200 or reply != b"got 7000":
            self.problem(f"http-in post got {status} {reply!r}")
            return "bad"
        status, _, body = http_get(BIND_V4, port, "/missing")
        if status != 404:
            self.problem(f"http-in missing got {status}")
            return "bad"
        return "ok"

    def start_flood(self, guest_port):
        port = self.host_port("udp", guest_port)
        self.floods[guest_port] = subprocess.Popen(
            [sys.executable, os.path.abspath(__file__), "flood", BIND_V4, str(port)],
            stdout=subprocess.PIPE,
            stderr=subprocess.DEVNULL,
        )
        return "ok"

    def stop_flood(self, guest_port):
        process = self.floods.pop(guest_port)
        process.terminate()
        process.wait(timeout=30)
        return "ok"

    def handle_echo(self, connection):
        while chunk := connection.recv(65536):
            connection.sendall(chunk)

    def handle_source(self, connection):
        words = read_line(connection).split()
        data = stream_bytes(int(words[0]), int(words[1]))
        connection.sendall(data)
        connection.sendall(f"crc={zlib.crc32(data):08x}\n".encode())

    def handle_sink(self, connection):
        words = read_line(connection).split()
        length, seed = int(words[0]), int(words[1])
        got = read_exactly(connection, length)
        if got != stream_bytes(length, seed):
            self.problem(f"the sink got {len(got)} of {length}, and they're not what they should be")
        connection.sendall(f"crc={zlib.crc32(got):08x} n={len(got)}\n".encode())

    def handle_quiet(self, connection):
        """Takes a connection and neither reads nor writes, for filling up a window."""
        words = read_line(connection)
        time.sleep(float(words or "5"))
        # What's still in the socket's buffers makes this a reset, rather than an orderly close.
        while chunk := connection.recv(65536):
            del chunk

    def handle_reset(self, connection):
        """Closes in a way that sends a reset rather than a FIN, for slirp to pass on as it sees fit."""
        connection.setsockopt(socket.SOL_SOCKET, socket.SO_LINGER, struct.pack("ii", 1, 0))

    def handle_udp_echo(self, bound, data, source):
        bound.sendto(data, source)

    def handle_dns(self, bound, data, source):
        answer = dns_answer(data)
        if answer is not None:
            bound.sendto(answer, source)

    def handle_sntp(self, bound, data, source):
        answer = sntp_answer(data, time.time())
        if answer is not None:
            bound.sendto(answer, source)

    def handle_coap(self, bound, data, source):
        """A small CoAP server. `/lossy` drops each request's first copy, to make clients retransmit, and `/one-block`
        says in Block2 that its answer is block 0 with no more to come, as RFC 7959 has a server do if it likes."""
        if len(data) < 4:
            return
        kind = (data[0] >> 4) & 3
        token_length = data[0] & 15
        code = data[1]
        message_id = data[2:4]
        token = data[4 : 4 + token_length]
        at = 4 + token_length
        path = []
        number = 0
        while at < len(data) and data[at] != 0xFF:
            delta = data[at] >> 4
            length = data[at] & 15
            at += 1
            if delta == 13:
                delta = data[at] + 13
                at += 1
            if length == 13:
                length = data[at] + 13
                at += 1
            number += delta
            if number == 11:
                path.append(data[at : at + length].decode())
            at += length
        payload = data[at + 1 :] if at < len(data) else b""
        location = "/" + "/".join(path)
        reply_kind = 2 if kind == 0 else 1  # An ACK for a confirmable, otherwise non-confirmable.
        reply_id = message_id
        if location == "/lossy" and bytes(message_id) not in self.dropped_coap:
            self.dropped_coap.add(bytes(message_id))
            return
        options = b""
        if code == 1 and location in ("/hello", "/lossy", "/one-block"):
            response = 0x45  # 2.05
            body = b"hello coap"
            if location == "/one-block":
                options = b"\xd1\x0a\x06"  # Number 13 + 10, a byte of it: block 0, no more, of 1024 bytes.
        elif code == 2 and location == "/echo":
            response = 0x44  # 2.04
            body = bytes(payload)
        else:
            response = 0x84  # 4.04
            body = b""
        header = bytes([0x40 | (reply_kind << 4) | token_length, response]) + reply_id + token
        bound.sendto(header + options + (b"\xff" + body if body else b""), source)

    def handle_tftp(self, bound, data, source):
        """RFC 1350 on a new port for each transfer."""
        opcode = struct.unpack("!H", data[:2])[0]
        fields = data[2:].split(b"\0")
        name = fields[0].decode()
        session = socket.socket(bound.family, socket.SOCK_DGRAM)
        session.bind((bound.getsockname()[0], 0))

        def run():
            with session:
                try:
                    if opcode == 1:
                        contents = self.tftp_files.get(name)
                        if contents is None:
                            session.sendto(struct.pack("!HH", 5, 1) + b"no such file\0", source)
                            return
                        tftp_rrq(session, source, contents)
                    elif opcode == 2:
                        self.written[name] = self.tftp_receive(session, source)
                except TimeoutError as error:
                    self.problem(f"tftp {name}: {error}")

        threading.Thread(target=run, daemon=True).start()

    def tftp_receive(self, session, source):
        session.sendto(struct.pack("!HH", 4, 0), source)
        received = bytearray()
        block = 1
        session.settimeout(10)
        while True:
            data, _ = session.recvfrom(1024)
            if len(data) < 4 or struct.unpack("!H", data[:2])[0] != 3:
                continue
            number = struct.unpack("!H", data[2:4])[0]
            session.sendto(struct.pack("!HH", 4, number), source)
            if number == (block & 0xFFFF):
                received += data[4:]
                block += 1
                if len(data) - 4 < 512:
                    return bytes(received)

    def handle_mqtt(self, connection):
        """A broker that's just enough: CONNECT, PUBLISH at QoS 0 and 1, SUBSCRIBE, PING, DISCONNECT, with what's
        published sent back to whoever's subscribed."""
        subscriptions = []
        while True:
            head = connection.recv(1)
            if not head:
                return
            multiplier, length = 1, 0
            while True:
                byte = connection.recv(1)[0]
                length += (byte & 127) * multiplier
                multiplier *= 128
                if not byte & 128:
                    break
            body = read_exactly(connection, length)
            kind = head[0] >> 4
            if kind == 1:
                if body[:6] != b"\x00\x04MQTT" or body[6] != 4:
                    self.problem(f"mqtt connect: {body!r}")
                    return
                connection.sendall(b"\x20\x02\x00\x00")
            elif kind == 3:
                qos = (head[0] >> 1) & 3
                topic_length = struct.unpack("!H", body[:2])[0]
                topic = body[2 : 2 + topic_length]
                at = 2 + topic_length
                packet_id = None
                if qos:
                    packet_id = body[at : at + 2]
                    at += 2
                payload = body[at:]
                if qos == 1:
                    connection.sendall(b"\x40\x02" + packet_id)
                if topic in subscriptions:
                    self.mqtt_send(connection, topic, payload)
            elif kind == 8:
                packet_id = body[:2]
                at = 2
                codes = b""
                while at < len(body):
                    topic_length = struct.unpack("!H", body[at : at + 2])[0]
                    subscriptions.append(body[at + 2 : at + 2 + topic_length])
                    at += 2 + topic_length + 1
                    codes += b"\x00"
                connection.sendall(bytes([0x90, 2 + len(codes)]) + packet_id + codes)
            elif kind == 12:
                connection.sendall(b"\xd0\x00")
            elif kind == 14:
                return
            else:
                self.problem(f"mqtt packet of type {kind}")
                return

    @staticmethod
    def mqtt_send(connection, topic, payload):
        body = struct.pack("!H", len(topic)) + topic + payload
        length = len(body)
        encoded = b""
        while True:
            byte = length % 128
            length //= 128
            encoded += bytes([byte | (128 if length else 0)])
            if not length:
                break
        connection.sendall(b"\x30" + encoded + body)

    def mqtt_publish_to_clients(self, _topic, _payload):
        return "unsupported"

    def handle_websocket(self, connection):
        """RFC 6455 from the server's side, by hand. Echoes, and pings first of all. At `/parts` it sends a message in
        two parts with a ping between them, and closes in the middle of another; at `/late` it answers a close only once
        it's been answered a ping, which it sends after having been told."""
        headers = b""
        while not headers.endswith(b"\r\n\r\n"):
            byte = connection.recv(1)
            if not byte:
                return
            headers += byte
        match = re.search(rb"(?i)sec-websocket-key: *([^\r]+)\r\n", headers)
        if not match or not re.search(rb"(?i)upgrade: *websocket", headers):
            self.problem(f"websocket handshake: {headers!r}")
            return
        accept = base64.b64encode(hashlib.sha1(match[1] + WS_GUID).digest())
        connection.sendall(
            b"HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n"
            b"Sec-WebSocket-Accept: " + accept + b"\r\n\r\n"
        )
        path = headers.split(b" ", 2)[1]
        if path == b"/parts":
            self.websocket_parts(connection)
            return
        if path != b"/late":
            ws_write_frame(connection, 9, b"are you there")
        while True:
            opcode, data = ws_read_frame(connection)
            if opcode is None:
                return
            if opcode == 8:
                if path == b"/late":
                    # Data that was on its way, and a ping, which 5.5.2 has answered until this end's close.
                    ws_write_frame(connection, 2, b"too late")
                    ws_write_frame(connection, 9, b"still there?")
                    pong = ws_read_frame(connection)
                    if pong != (10, b"still there?"):
                        self.problem(f"websocket: {pong} for a ping after its close")
                ws_write_frame(connection, 8, data)
                self.websocket_over(connection)
                return
            if opcode == 10:
                if data != b"are you there":
                    self.problem(f"websocket pong said {data!r}")
                continue
            ws_write_frame(connection, opcode, data)

    def websocket_over(self, connection):
        """RFC 6455 5.5.1: each end says it once."""
        more = connection.recv(64)
        if more:
            self.problem(f"websocket: more after its close: {more!r}")

    def websocket_parts(self, connection):
        ws_write_frame(connection, 1, b"one ", last=False)
        ws_write_frame(connection, 9, b"in between")
        ws_write_frame(connection, 0, b"two")
        ws_write_frame(connection, 1, b"three ", last=False)
        why = struct.pack("!H", 1001) + b"going away"
        ws_write_frame(connection, 8, why)
        for wanted in ((10, b"in between"), (8, why)):
            got = ws_read_frame(connection)
            if got != wanted:
                self.problem(f"websocket: {got}, not {wanted}")
        self.websocket_over(connection)


# MAVLink 2, by hand from mavlink.io's description of the frame, for a ground station to the image's vehicle.
# Each message is its ID, CRC_EXTRA and struct layout in wire order: largest fields first, extensions last.
MAV_MESSAGES = {
    "HEARTBEAT": (0, 50, "<IBBBBB"),
    "SYS_STATUS": (1, 124, "<IIIHHhHHHHHHbIII"),
    "PARAM_REQUEST_READ": (20, 214, "<hBB16s"),
    "PARAM_REQUEST_LIST": (21, 159, "<BB"),
    "PARAM_VALUE": (22, 220, "<fHH16sB"),
    "PARAM_SET": (23, 168, "<fBB16sB"),
    "ATTITUDE": (30, 39, "<Iffffff"),
    "GLOBAL_POSITION_INT": (33, 104, "<IiiiihhhH"),
    "COMMAND_LONG": (76, 152, "<fffffffHBBB"),
    "COMMAND_ACK": (77, 143, "<HBBiBB"),
}
MAV_BY_ID = {mid: (name, extra, layout) for name, (mid, extra, layout) in MAV_MESSAGES.items()}
# Both ends sign with this, which the image's test has too.
MAV_KEY = hashlib.sha256(b"hermes mavlink test key").digest()
MAV_CMD_REQUEST_MESSAGE = 512
MAV_RESULT_ACCEPTED = 0


def mav_crc(data, crc=0xFFFF):
    """CRC-16/MCRF4XX, which MAVLink calls X.25's."""
    for byte in data:
        tmp = byte ^ (crc & 0xFF)
        tmp = (tmp ^ (tmp << 4)) & 0xFF
        crc = ((crc >> 8) ^ (tmp << 8) ^ (tmp << 3) ^ (tmp >> 4)) & 0xFFFF
    return crc


def mav_pack(name, values, seq, system, component, key=None, link_id=0, timestamp=0):
    """A frame of a message, its trailing zeros left off but for the first byte, signed if there's a key."""
    mid, extra, layout = MAV_MESSAGES[name]
    payload = struct.pack(layout, *values).rstrip(b"\0") or b"\0"
    header = struct.pack("<BBBBBBBBBB", 0xFD, len(payload), 1 if key else 0, 0, seq & 0xFF, system, component,
                         mid & 0xFF, (mid >> 8) & 0xFF, mid >> 16)
    crc = mav_crc(bytes([extra]), mav_crc(header[1:] + payload))
    frame = header + payload + struct.pack("<H", crc)
    if key:
        frame += bytes([link_id]) + timestamp.to_bytes(6, "little")
        frame += hashlib.sha256(key + frame).digest()[:6]
    return frame


def mav_unpack(data, key=None):
    """The frames in a datagram, each a dict, or raises ValueError at the first thing wrong with one."""
    frames = []
    while data:
        if data[0] != 0xFD or len(data) < 12:
            raise ValueError(f"not a MAVLink 2 frame: {data[:12].hex()}")
        length, flags, _compat, seq, system, component = data[1:7]
        mid = data[7] | data[8] << 8 | data[9] << 16
        end = 10 + length + 2 + (13 if flags & 1 else 0)
        if len(data) < end or mid not in MAV_BY_ID:
            raise ValueError(f"message {mid} of {length} bytes in {len(data)}")
        name, extra, layout = MAV_BY_ID[mid]
        payload = data[10:10 + length]
        (crc,) = struct.unpack_from("<H", data, 10 + length)
        if crc != mav_crc(bytes([extra]), mav_crc(data[1:10 + length])):
            raise ValueError(f"{name}: bad CRC")
        frame = {"name": name, "seq": seq, "system": system, "component": component, "signed": bool(flags & 1)}
        if flags & 1:
            signature = data[12 + length:end]
            frame["link_id"] = signature[0]
            frame["timestamp"] = int.from_bytes(signature[1:7], "little")
            if key is not None and hashlib.sha256(key + data[:end - 6]).digest()[:6] != signature[7:]:
                raise ValueError(f"{name}: bad signature")
        size = struct.calcsize(layout)
        frame["fields"] = struct.unpack(layout, payload[:size].ljust(size, b"\0"))
        frames.append(frame)
        data = data[end:]
    return frames


class MavlinkGcs:
    """A ground station, for one vehicle: the image. It answers the vehicle's first heartbeat with its own,
    asks for GLOBAL_POSITION_INT by COMMAND_LONG and for every parameter, then sets one. In between, it sends a
    heartbeat with a wrong signature and one it's sent before, which the vehicle has to refuse. Everything it
    gets has to be signed, rightly, numbered in turn, and say what the test's vehicle says."""

    SYSTEM, COMPONENT, LINK_ID = 255, 190, 2
    # What the image's vehicle has, as its test does.
    PARAMS = {b"RATE_RLL_P": 0.15, b"RATE_PIT_P": 0.15, b"THR_HOVER": 0.4}

    def __init__(self, peer):
        self.peer = peer
        self.lock = threading.Lock()
        self.done = threading.Event()
        self.problems = []
        self.vehicle = None
        self.seq = 0
        self.timestamp = 1000
        self.first_heartbeat = None
        self.last_seq = None
        self.last_timestamp = 0
        self.seen = {}
        self.ack = None
        self.position = None
        self.params = {}
        self.set_sent = False

    def problem(self, text):
        self.problems.append(text)
        self.peer.problem(f"mavlink: {text}")

    def send(self, bound, name, values, key=MAV_KEY):
        self.timestamp += 1
        frame = mav_pack(name, values, self.seq, self.SYSTEM, self.COMPONENT, key, self.LINK_ID, self.timestamp)
        self.seq += 1
        bound.sendto(frame, self.vehicle)
        return frame

    def handle(self, bound, data, source):
        with self.lock:
            try:
                frames = mav_unpack(data, MAV_KEY)
            except ValueError as error:
                self.problem(str(error))
                return
            for frame in frames:
                self.take(bound, frame, source)

    def take(self, bound, frame, source):
        name, fields = frame["name"], frame["fields"]
        if not frame["signed"]:
            self.problem(f"{name} wasn't signed")
        elif frame["timestamp"] <= self.last_timestamp:
            self.problem(f"{name}'s timestamp {frame['timestamp']} isn't after {self.last_timestamp}")
        else:
            self.last_timestamp = frame["timestamp"]
        if self.last_seq is not None and frame["seq"] != (self.last_seq + 1) & 0xFF:
            self.problem(f"{name} has sequence {frame['seq']} after {self.last_seq}")
        self.last_seq = frame["seq"]
        if (frame["system"], frame["component"]) != (1, 1):
            self.problem(f"{name} from {frame['system']}/{frame['component']}")
        self.seen[name] = self.seen.get(name, 0) + 1
        if name == "HEARTBEAT" and self.vehicle is None:
            if fields != (0, 2, 3, 0x81, 4, 3):
                self.problem(f"the vehicle's heartbeat says {fields}")
            self.vehicle = source
            self.first_heartbeat = self.send(bound, "HEARTBEAT", (0, 6, 8, 0, 4, 3))
            self.send(bound, "HEARTBEAT", (0, 6, 8, 0, 4, 3), key=bytes(32))
            self.send(bound, "COMMAND_LONG", (33.0, 0, 0, 0, 0, 0, 0, MAV_CMD_REQUEST_MESSAGE, 1, 1, 0))
            bound.sendto(self.first_heartbeat, self.vehicle)
            self.send(bound, "PARAM_REQUEST_LIST", (1, 1))
        elif name == "COMMAND_ACK":
            self.ack = fields
            if fields[:2] != (MAV_CMD_REQUEST_MESSAGE, MAV_RESULT_ACCEPTED) or fields[4:] != (self.SYSTEM, self.COMPONENT):
                self.problem(f"COMMAND_ACK says {fields}")
        elif name == "GLOBAL_POSITION_INT":
            self.position = fields
            if fields[1:] != (473977420, 85455940, 488000, 10000, -12, 34, -5, 27000):
                self.problem(f"GLOBAL_POSITION_INT says {fields}")
        elif name == "ATTITUDE":
            if fields[1:4] != (0.5, -0.25, 3.0):
                self.problem(f"ATTITUDE says {fields}")
        elif name == "PARAM_VALUE":
            value, count, index, param_id, kind = fields
            param_id = param_id.rstrip(b"\0")
            if count != len(self.PARAMS) or kind != 9 or param_id not in self.PARAMS:
                self.problem(f"PARAM_VALUE says {fields}")
                return
            if self.set_sent and param_id == b"RATE_RLL_P":
                if abs(value - 0.2) > 1e-6:
                    self.problem(f"RATE_RLL_P was set to 0.2 and says {value}")
                self.done.set()
                return
            if list(self.PARAMS).index(param_id) != index or abs(value - self.PARAMS[param_id]) > 1e-6:
                self.problem(f"PARAM_VALUE says {fields}")
            self.params[index] = value
            if len(self.params) == len(self.PARAMS) and not self.set_sent:
                self.set_sent = True
                self.send(bound, "PARAM_SET", (0.2, 1, 1, b"RATE_RLL_P", 9))

    def verdict(self):
        """Waits for it all to have happened, and says what didn't."""
        self.done.wait(timeout=60)
        with self.lock:
            wanted = ("HEARTBEAT", "SYS_STATUS", "ATTITUDE", "GLOBAL_POSITION_INT", "COMMAND_ACK")
            missing = [name for name in wanted if not self.seen.get(name)]
            if not self.done.is_set():
                missing.append("PARAM_VALUE after PARAM_SET")
            if missing:
                return "missing " + ",".join(missing)
            if self.problems:
                return "problems " + "; ".join(self.problems)
            return f"ok heartbeats={self.seen['HEARTBEAT']} params={len(self.params)}"


def flood_main(host, port):
    """As much as it can send, until told to stop."""
    with socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as sock:
        payload = b"x" * 64
        address = (host, int(port))
        while True:
            try:
                sock.sendto(payload, address)
            except OSError:
                time.sleep(0.003)


class RawPeer:
    """The other end of QEMU's `-netdev socket,connect=`: frames, and no stack at all between here and the image.
    So what's sent is exactly what's written here, and what comes back gets looked at byte by byte with
    arithmetic of this module's own, rather than the image's. It's played by `script`, once QEMU connects."""

    GUEST_MAC = bytes.fromhex("525400123456")
    MY_MAC = bytes.fromhex("525400abcdef")
    GUEST_IP = bytes([192, 168, 77, 2])
    MY_IP = bytes([192, 168, 77, 1])
    GUEST_PORT = 9000

    def __init__(self, seed=1):
        self.listener = socket.create_server((BIND_V4, 0))
        self.port = self.listener.getsockname()[1]
        self.problems = []
        self.results = []
        self.connection = None
        self.pending = bytearray()
        self.stop = threading.Event()
        self.random = random.Random(seed)
        self.thread = threading.Thread(target=self._run, daemon=True)
        self.thread.start()

    def _run(self):
        self.listener.settimeout(60)
        try:
            self.connection, _ = self.listener.accept()
            self.connection.settimeout(60)
            self.script()
        except Exception as error:  # pylint: disable=broad-except
            self.problems.append(f"the raw peer: {error!r}")

    def send_frame(self, frame):
        self.connection.sendall(struct.pack("!I", len(frame)) + frame)

    def read_frame(self):
        """The next whole frame, from what's been read already or by waiting for more. Blocks for up to a minute."""
        while True:
            if len(self.pending) >= 4:
                size = struct.unpack("!I", self.pending[:4])[0]
                if len(self.pending) >= 4 + size:
                    frame = bytes(self.pending[4 : 4 + size])
                    del self.pending[: 4 + size]
                    return frame
            chunk = self.connection.recv(65536)
            if not chunk:
                raise EOFError("QEMU went away")
            self.pending += chunk

    def frame_matching(self, test, what):
        deadline = time.monotonic() + 60
        while time.monotonic() < deadline:
            frame = self.read_frame()
            if test(frame):
                return frame
        raise TimeoutError(f"no sign of {what}")

    def asking_until(self, frame, test, what):
        """Sends a frame every little while until the answer it's looking for comes."""
        self.connection.settimeout(0.2)
        deadline = time.monotonic() + 60
        try:
            while time.monotonic() < deadline:
                self.send_frame(frame)
                try:
                    while True:
                        answer = self.read_frame()
                        if test(answer):
                            return answer
                except socket.timeout:
                    pass
        finally:
            self.connection.settimeout(60)
        raise TimeoutError(f"no sign of {what}")

    @staticmethod
    def checksum(data):
        if len(data) % 2:
            data += b"\0"
        total = sum(struct.unpack(f"!{len(data) // 2}H", data))
        while total >> 16:
            total = (total & 0xFFFF) + (total >> 16)
        return ~total & 0xFFFF

    def ipv4(self, protocol, payload, src=None, dst=None, ident=1, flags=0x4000):
        src = src or self.MY_IP
        dst = dst or self.GUEST_IP
        header = struct.pack("!BBHHHBBH4s4s", 0x45, 0, 20 + len(payload), ident, flags, 64, protocol, 0, src, dst)
        return header[:10] + struct.pack("!H", self.checksum(header)) + header[12:] + payload

    def ethernet(self, ethertype, payload, dst=None, src=None):
        return (dst or self.GUEST_MAC) + (src or self.MY_MAC) + struct.pack("!H", ethertype) + payload

    def udp(self, port, data, src=None):
        src = src or self.MY_IP
        length = 8 + len(data)
        pseudo = src + self.GUEST_IP + struct.pack("!BBH", 0, 17, length)
        header = struct.pack("!HHHH", 4000, port, length, 0)
        sum_ = self.checksum(pseudo + header + data) or 0xFFFF
        return header[:6] + struct.pack("!H", sum_) + data

    def arp_request(self):
        return self.ethernet(
            0x0806,
            struct.pack("!HHBBH6s4s6s4s", 1, 0x0800, 6, 4, 1, self.MY_MAC, self.MY_IP, b"\0" * 6, self.GUEST_IP),
            dst=b"\xff" * 6,
        )

    def script(self):
        # ARP, checked by this end's reading of it. QEMU connects long before the image has an address.
        reply = self.asking_until(self.arp_request(), lambda f: f[12:14] == b"\x08\x06" and f[20:22] == b"\0\x02", "an ARP reply")
        if reply[0:6] != self.MY_MAC or reply[22:28] != self.GUEST_MAC or reply[28:32] != self.GUEST_IP:
            self.problems.append(f"the ARP reply was {reply.hex()}")
        if reply[32:38] != self.MY_MAC or reply[38:42] != self.MY_IP:
            self.problems.append(f"the ARP reply's target was {reply.hex()}")
        # An echo, also.
        data = bytes(range(64))
        icmp = struct.pack("!BBHHH", 8, 0, 0, 0x1234, 7) + data
        icmp = icmp[:2] + struct.pack("!H", self.checksum(icmp)) + icmp[4:]
        self.send_frame(self.ethernet(0x0800, self.ipv4(1, icmp)))
        echo = self.frame_matching(lambda f: f[12:14] == b"\x08\x00" and f[23] == 1, "an ICMP echo reply")
        header_length = (echo[14] & 15) * 4
        if self.checksum(echo[14 : 14 + header_length]):
            self.problems.append("the echo reply's IP checksum")
        body = echo[14 + header_length :]
        if body[0] != 0 or self.checksum(body[: 8 + len(data)]) or body[4:8] != struct.pack("!HH", 0x1234, 7):
            self.problems.append(f"the echo reply was {body.hex()}")
        if body[8 : 8 + len(data)] != data:
            self.problems.append("the echo reply's data")
        # UDP to the image, whose answer is what it was sent, so that this is seen to have got through.
        self.send_frame(self.ethernet(0x0800, self.ipv4(17, self.udp(self.GUEST_PORT, b"first"))))
        self.expect_udp(b"first")
        # Everything malformed that can be thought of, and then randomly so, with no answer expected,
        # and the proof that it's come to no harm being that it's still answering.
        self.send_hostile(3000)
        # Asked until it's answered: a controller that drops what overruns its ring, as QEMU's igb does and real
        # ones do, may still be full of the garbage when this comes.
        second = self.ethernet(0x0800, self.ipv4(17, self.udp(self.GUEST_PORT, b"second")))
        self.expect_udp(b"second", self.asking_until(second, self.is_udp_echo(b"second"), "the echo of b'second'"))
        # Then a flood of what's valid, for as long as the image is busy showing that it can do other things.
        frame = self.ethernet(0x0800, self.ipv4(17, self.udp(self.GUEST_PORT + 1, b"f" * 32)))
        while not self.stop.is_set():
            try:
                self.send_frame(frame)
                self.drain()
            except OSError:
                # The image has finished, and QEMU with it, without waiting to hear this.
                break
        self.results.append("flood over")

    def drain(self):
        """Takes what's come in with no waiting, so that QEMU's socket doesn't fill and stop it. Whole frames
        are still there for `read_frame` afterwards."""
        self.connection.setblocking(False)
        try:
            while True:
                chunk = self.connection.recv(65536)
                if not chunk:
                    self.stop.set()
                    return
                self.pending += chunk
                # During the flood nobody's going to read what comes back, so it can't be left to grow.
                if len(self.pending) > 1 << 20:
                    del self.pending[:]
        except BlockingIOError:
            pass
        except OSError:
            self.stop.set()
        finally:
            if not self.stop.is_set():
                self.connection.setblocking(True)
                self.connection.settimeout(60)

    @staticmethod
    def is_udp_echo(data):
        return lambda f: f[12:14] == b"\x08\x00" and f[23] == 17 and f[42 : 42 + len(data)] == data

    def expect_udp(self, data, frame=None):
        if frame is None:
            frame = self.frame_matching(self.is_udp_echo(data), f"the echo of {data!r}")
        length = struct.unpack("!H", frame[38:40])[0]
        carried = frame[34:34 + length]
        pseudo = frame[26:34] + struct.pack("!BBH", 0, 17, length)
        if self.checksum(pseudo + carried):
            self.problems.append("the UDP checksum of what came back")

    def send_hostile(self, count):
        rng = self.random
        seeds = [
            self.arp_request(),
            self.ethernet(0x0800, self.ipv4(17, self.udp(self.GUEST_PORT, b"hello"))),
            self.ethernet(0x0800, self.ipv4(6, b"\0" * 20)),
            self.ethernet(0x0800, self.ipv4(1, b"\x08\0\0\0\0\0\0\0")),
            self.ethernet(0x86DD, b"\x60\0\0\0\0\x08\x3a\xff" + b"\xfe\x80" + b"\0" * 14 + b"\xff\x02" + b"\0" * 13 + b"\x01" + b"\x86\0\0\0\0\0\0\0"),
            self.ethernet(0x0800, self.ipv4(17, b"x" * 100, flags=0x2000)),
            self.ethernet(0x0800, self.ipv4(17, b"x" * 8, ident=9, flags=0x20ff)),
        ]
        specials = [
            b"",
            b"\xff" * 13,
            self.ethernet(0x0800, b""),
            self.ethernet(0x0800, b"\x45"),
            self.ethernet(0x0800, b"\x4f" + b"\0" * 19),
            self.ethernet(0x86DD, b"\x60" + b"\0" * 39),
            self.ethernet(0x0806, b"\0" * 8),
        ]
        for frame in specials:
            if frame:
                self.send_frame(frame)
        for index in range(count):
            frame = bytearray(rng.choice(seeds))
            for _ in range(rng.randrange(1, 5)):
                frame[rng.randrange(len(frame))] = rng.randrange(256)
            if rng.randrange(3) == 0:
                del frame[rng.randrange(len(frame)) :]
            if len(frame) >= 14:
                self.send_frame(bytes(frame))
            if index % 16 == 15:
                # These are to be looked at, not to overrun a ring that drops, as QEMU's igb does, rather than
                # holding QEMU back, as virtio-net and e1000e do; the flood afterwards is for overrunning. So every
                # 16, fewer than any ring here holds, wait for the image to echo a datagram sent after them, which
                # it can only do once it has taken them in. A pause of a fixed length was overrun by host stalls.
                mark = b"sync%05d" % index
                self.asking_until(
                    self.ethernet(0x0800, self.ipv4(17, self.udp(self.GUEST_PORT, mark))),
                    self.is_udp_echo(mark),
                    f"the echo of {mark!r}",
                )


def parse_usernet(text):
    """(protocol, guest port) to host port, from `info usernet`, whose format is as it is for people."""
    table = {}
    for match in re.finditer(r"(TCP|UDP)\[HOST_FORWARD\]\s+\d+\s+\S+\s+(\d+)\s+\S+\s+(\d+)", text):
        table[(match[1].lower(), int(match[3]))] = int(match[2])
    return table


class Monitor:
    """QEMU's monitor on a socket, to find out what port `hostfwd` got, as it's asked for port 0 so that no
    two tests running at once can ever want the same one."""

    def __init__(self):
        self.ours, self.theirs = socket.socketpair()
        self.ours.settimeout(60)

    def qemu_args(self):
        return ["-chardev", f"socket,id=peer-monitor,fd={self.theirs.fileno()}", "-mon", "chardev=peer-monitor,mode=readline"]

    def fds(self):
        return [self.theirs.fileno()]

    def read_prompt(self):
        text = b""
        while not text.endswith(MONITOR_PROMPT):
            chunk = self.ours.recv(65536)
            if not chunk:
                break
            text += chunk
        return text.decode("utf-8", "replace")

    def usernet(self):
        self.theirs.close()
        self.read_prompt()
        self.ours.sendall(b"info usernet\n")
        return parse_usernet(self.read_prompt())


if __name__ == "__main__" and sys.argv[1:2] == ["flood"]:
    flood_main(sys.argv[2], sys.argv[3])
